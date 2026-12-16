//! Hardware video decoding (cargo feature `hwdec`): NVDEC through the NVIDIA driver's
//! `libcuda` / `libnvcuvid`, VA-API through `libva` / `libva-drm` (Linux), and VideoToolbox on
//! macOS. On Linux and Windows nothing is linked: the libraries are opened with `dlopen` on
//! first use, so the same binary runs on a machine without them and decodes on the CPU instead,
//! with a note saying why ([`notes`]). macOS links its system frameworks.
//!
//! What to use comes from the input's `-hwaccel` (FFmpeg's option names, [`Request::parse`]),
//! or `RETINA_HWDEC` for the other commands: `auto` (the default), `cuda`/`nvdec`, `vaapi`,
//! `videotoolbox` or `none`. `auto` takes the GPU only when the decode is big enough to win ([`select`]); every
//! choice falls back to the CPU when the GPU cannot take the stream (no driver, a codec or
//! format the engine refuses, not enough free video memory), with a note.

#[cfg(all(feature = "hwdec", any(target_os = "linux", windows)))]
pub mod dl;
#[cfg(all(feature = "hwdec", any(target_os = "linux", windows)))]
pub mod nvdec;
#[cfg(all(feature = "hwdec", any(target_os = "linux", windows)))]
pub mod nvml;
#[cfg(all(feature = "hwdec", target_os = "linux"))]
pub mod vaapi;
#[cfg(all(feature = "hwdec", target_os = "macos"))]
pub mod videotoolbox;

use super::codec::{Codec, Decoder, StreamInfo};
use anyhow::{bail, Result};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Nvdec,
    Vaapi,
    VideoToolbox,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Nvdec => "nvdec",
            Backend::Vaapi => "vaapi",
            Backend::VideoToolbox => "videotoolbox",
        }
    }
}

/// What `-hwaccel` asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Use the GPU when it wins (the default).
    #[default]
    Auto,
    /// `none`: the CPU.
    Off,
    /// `cuda` / `nvdec`.
    Nvdec,
    /// `vaapi`.
    Vaapi,
    /// `videotoolbox` (macOS).
    VideoToolbox,
    /// A method FFmpeg knows that this build does not have (videotoolbox elsewhere, d3d11va, qsv, ...):
    /// decoded on the CPU, with a note.
    Other(String),
}

/// One input's hardware decoding request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub mode: Mode,
    /// `-hwaccel_device`: a CUDA device number for NVDEC, a DRM render node for VA-API.
    pub device: Option<String>,
}

/// FFmpeg's `-hwaccel` methods (`ffmpeg -hwaccels`).
const KNOWN: &[&str] = &["vdpau", "qsv", "drm", "opencl", "vulkan", "videotoolbox", "d3d11va", "d3d12va", "dxva2", "mediacodec", "amf", "rkmpp"];

impl Request {
    /// `-hwaccel NAME` and `-hwaccel_device DEV`.
    pub fn parse(hwaccel: Option<&str>, device: Option<&str>) -> Result<Request> {
        let mode = match hwaccel.unwrap_or("auto") {
            "auto" => Mode::Auto,
            "none" => Mode::Off,
            "cuda" | "nvdec" | "cuvid" => Mode::Nvdec,
            "vaapi" => Mode::Vaapi,
            "videotoolbox" if cfg!(target_os = "macos") => Mode::VideoToolbox,
            n if KNOWN.contains(&n) => Mode::Other(n.to_string()),
            n if cfg!(target_os = "macos") => bail!("Unrecognized hwaccel: {n}.\nSupported hwaccels: videotoolbox (and auto, none)"),
            n => bail!("Unrecognized hwaccel: {n}.\nSupported hwaccels: cuda vaapi (and auto, none)"),
        };
        Ok(Request { mode, device: device.map(str::to_string) })
    }
    /// The request for commands without `-hwaccel`: `RETINA_HWDEC` (`auto` when unset).
    pub fn from_env() -> Request {
        let v = std::env::var("RETINA_HWDEC").unwrap_or_default();
        let name = match v.as_str() {
            "" => "auto",
            "off" | "0" | "cpu" => "none",
            n => n,
        };
        Request::parse(Some(name), std::env::var("RETINA_HWDEC_DEVICE").ok().as_deref()).unwrap_or_default()
    }
}

/// The size a hardware decoder scales to (displayed orientation) when the pictures will be
/// scaled to `tw × th`: about three times that, never more than the source, same aspect.
/// The CPU's filter takes it the rest of the way, which keeps its quality: NVDEC's output
/// stage straight to 320 px gives 35 dB against the CPU's area filter, to 960 px and then the
/// CPU 54.6 dB; radeonsi's VPP aliases (24 dB straight, 46 dB from 1280 px). `None`: the
/// source is not much bigger than the target, there is nothing to win.
///
/// Off unless `RETINA_HWDEC_PRESCALE=K` asks for it (K times the target, 3 was the old
/// default): the CPU's `scale` gives FFmpeg's bytes only from the full picture, and full scans
/// stay under FFmpeg's time without it (4K H.264 scale+scdet: 0.63 s against 0.39 s with it).
pub fn prescale(sw: u32, sh: u32, tw: u32, th: u32) -> Option<(u32, u32)> {
    if sw == 0 || sh == 0 || tw == 0 || th == 0 {
        return None;
    }
    let k: u32 = std::env::var("RETINA_HWDEC_PRESCALE").ok().and_then(|s| s.parse().ok())?;
    prescale_by(sw, sh, tw, th, k)
}

/// The prescale size at `k` times the target.
fn prescale_by(sw: u32, sh: u32, tw: u32, th: u32, k: u32) -> Option<(u32, u32)> {
    if sw == 0 || sh == 0 || tw == 0 || th == 0 {
        return None;
    }
    let k = k.max(1);
    let w = (tw * k).max(2);
    if w * 3 / 2 >= sw || th * k * 3 / 2 >= sh {
        return None;
    }
    let h = ((w as u64 * sh as u64 + sw as u64 / 2) / sw as u64) as u32;
    Some((w & !1, h.max(2) & !1))
}

/// How much a decode run reads: the compressed bytes and the pictures it decodes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Work {
    pub bytes: u64,
    pub pixels: u64,
    /// Nothing reads the decoded pictures (a plain decode to a null output): NVDEC's time is
    /// then mostly reading them back, with no work of the consumer's to free the CPU for.
    pub blind: bool,
    /// Every picture is a range of its own (a scan of key frames): the hardware decoder starts
    /// again at each one.
    pub scattered: bool,
}

/// `auto` takes the GPU from this much work on. Starting the GPU costs about 0.13 s (driver,
/// context, decoder), and how fast the CPU decodes depends on the codec (rav1d is several times
/// slower than the VP9 decoders), so the break-even point is per codec. Measured on a 9800X3D
/// with an RTX 5080 (the hwdec report has the table): a 20 KB 720p UI capture decodes in 0.07 s
/// on the CPU and 0.5 s on the GPU (too little data); 0.5 s of 4K VP9 (124 Mpx) 0.23 s on the
/// CPU and 0.36 s with NVDEC; 2 s of it (500 Mpx) 1.2 s and 0.65 s; 1 s of 1080p H.264
/// (124 Mpx) 0.43 s and 0.32 s; 0.5 s of 4K AV1 (250 Mpx) 1.9 s and 0.53 s.
/// `RETINA_HWDEC_MIN_BYTES` / `RETINA_HWDEC_MIN_PIXELS` override it.
pub const MIN_BYTES: u64 = 256 << 10;

/// Pixels to decode from which `auto` takes the GPU, per codec.
///
/// macOS (VideoToolbox, measured on an M2 Pro against Retina's CPU decoders with NEON, median
/// of 5): starting a session costs 0.07 to 0.1 s; 4K H.264 wins from about 3 s (0.36 s against
/// 0.46 s for 6 s, 1080p 6 s is even), 4K HEVC from 0.5 s (0.34 s against 0.98 s for 6 s), and
/// VP9 never does: the media engine decodes 4K VP9 at 140 frames/s, libvpx with threads at 250
/// (1.04 s against 0.56 s for 6 s), so `auto` keeps VP9 on the CPU there. AV1 has no measurement
/// (no engine on M1/M2): the CPU threshold of the other platforms, rav1d being slower still on ARM.
pub fn min_pixels(codec: Codec) -> u64 {
    if cfg!(target_os = "macos") {
        return match codec {
            Codec::Av1 => 30_000_000,
            Codec::H264 => 800_000_000,
            Codec::Hevc => 150_000_000,
            Codec::Vp9 | Codec::Vp8 => u64::MAX,
            Codec::Ffv1 => u64::MAX,
        };
    }
    match codec {
        Codec::Av1 => 30_000_000,
        Codec::H264 => 60_000_000,
        Codec::Hevc => 120_000_000,
        Codec::Vp9 | Codec::Vp8 => 200_000_000,
        Codec::Ffv1 => u64::MAX,
    }
}

/// Decoder threads from which `auto` keeps `codec` on the CPU at any length: the CPU decoders
/// then beat the platform's hardware decoder however much there is to decode.
///
/// VP8 on NVDEC (Linux, Windows): measured on a 9800X3D with an RTX 5080, `-f null` decode,
/// interleaved runs: 4K 6 s takes 0.62 s on the CPU with 8 threads against 1.24 s through
/// NVDEC (FFmpeg 0.40 s), 1080p 6 s 0.33 s against 0.88 s, 1080p 30 s 2.6 s against 2.8 s
/// and scdet over it 4.3 s against 6.7 s; with 4 threads 4K 1.3 s against 1.8 s. With 1 or 2
/// threads NVDEC is level or ahead (4K 2.65 s against 2.36 s at 1 thread, 1080p 30 s 3.8 s
/// against 2.9 s at 2), so below 4 threads the pixel threshold still decides.
///
/// The rest measured the same way (2026-12-14, 4K dev clips, `-hwaccel none` against
/// `-hwaccel cuda`, idle host and again at load 30, where the GPU gains):
/// - VP9, every job: idle, 8 threads, a 30 s decode 1.72 s on the CPU against 2.96 s, the
///   sheet 0.54 s against 0.65 s, scdet and blackdetect level; 16 threads 1.68 s against
///   2.80 s. At load 30: 4 threads 6.2 s against 7.8 s, 2 threads 10.1 s against 5.5 s.
/// - AV1, decodes whose pictures nobody reads (`blind`: `-f null` after picture-blind filters):
///   8 threads 4.68 s against 4.92 s idle, 7.7 s against 10.8 s at load 30; 16 threads level
///   idle, 8.2 s against 9.8 s at load. When something reads the pictures, its work runs on
///   the CPU beside the decoder, and NVDEC wins (scdet 0.73 of FFmpeg against 1.02, the sheet
///   0.32 against 0.85); a transcode is encoder-bound either way (AV1 6 s 4K to x264 veryfast,
///   8 threads: 13.4 to 14.5 s on the CPU, 13.4 to 16.8 s with NVDEC). Those keep NVDEC.
/// - H.264 blind decodes from 16 threads: 3.22 s against 3.64 s idle (60 s clip); at 8 threads
///   NVDEC wins (3.70 s against 4.67 s).
/// - HEVC: NVDEC wins at 8 and 16 threads (60 s decode 3.26 s against 5.68 s).
///
/// Scans of key frames (`scattered`; `retina analyze` on 16 min or more, 2026-12-15): NVDEC
/// spends 12 to 25 ms on each picture whatever its size. 480 key frames of a 720p file: AV1
/// 7.5 s through NVDEC against 1.0 s on the CPU with 4 threads (0.6 s with 16), H.264 5.7 s
/// against 2.1 s, HEVC 6.0 s against 1.2 s; 4K AV1 12.1 s against 10.8 s, 4K H.264 level, and
/// 4K HEVC 10.4 s against 19.6 s with 4 threads, 9.6 s with 6, 8.8 s with 16. With 2 threads the
/// CPU stays ahead or level for the others. So: the CPU, but for HEVC above 1080p with fewer
/// than 6 threads.
///
/// `RETINA_HWDEC_MIN_PIXELS` (an explicit threshold) overrides this too.
pub fn cpu_from_threads(codec: Codec, blind: bool, scattered: bool, frame: u64) -> Option<usize> {
    if cfg!(target_os = "macos") {
        // VideoToolbox: VP8 and VP9 stay on the CPU by `min_pixels`; nothing measured here.
        return None;
    }
    match codec {
        Codec::Hevc if scattered && frame > 2_100_000 => Some(6),
        _ if scattered => Some(1),
        Codec::Vp8 | Codec::Vp9 => Some(4),
        Codec::Av1 if blind => Some(8),
        Codec::H264 if blind => Some(16),
        _ => None,
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

static NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static USED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Record a note (once per distinct message): why the GPU was not used, or what it did.
pub fn note(msg: String) {
    let mut n = NOTES.lock().unwrap();
    if !n.contains(&msg) {
        if std::env::var_os("RETINA_HWDEC_LOG").is_some() {
            eprintln!("retina hwdec: {msg}");
        }
        n.push(msg);
    }
}

/// The notes recorded in this process, for the JSON output or the log.
pub fn notes() -> Vec<String> {
    NOTES.lock().unwrap().clone()
}

/// Backends that decoded something in this process.
pub fn used() -> Vec<&'static str> {
    USED.lock().unwrap().clone()
}

/// Record that `b` decoded (a range, without handing it back to the CPU).
pub fn mark_used(b: Backend) {
    let mut u = USED.lock().unwrap();
    if !u.contains(&b.name()) {
        u.push(b.name());
    }
}

/// How many decoder instances may run at once on the hardware (each holds its own surfaces).
pub fn parallel() -> usize {
    std::env::var("RETINA_HWDEC_JOBS").ok().and_then(|s| s.parse().ok()).unwrap_or(2).max(1)
}

/// The backend to decode this stream with, or `None` for the CPU (with a note saying why).
pub fn select(codec: Codec, info: &StreamInfo, req: &Request, work: Work) -> Option<Backend> {
    let order = match &req.mode {
        Mode::Off => return None,
        Mode::Other(n) => {
            note(format!("-hwaccel {n} is not available in this build: decoding on the CPU"));
            return None;
        }
        Mode::Auto => {
            let (mb, mp) = (env_u64("RETINA_HWDEC_MIN_BYTES", MIN_BYTES), env_u64("RETINA_HWDEC_MIN_PIXELS", min_pixels(codec)));
            if mp == u64::MAX {
                note(format!("auto: {} decoded on the CPU, faster than this platform's hardware decoder for it", codec.name()));
                return None;
            }
            let threads = crate::media::decode::decode_threads();
            if let Some(t) = cpu_from_threads(codec, work.blind, work.scattered, info.width as u64 * info.height as u64)
                .filter(|&t| threads >= t && std::env::var_os("RETINA_HWDEC_MIN_PIXELS").is_none())
            {
                note(format!(
                    "auto: {} decoded on the CPU, faster than this platform's hardware decoder for it with {threads} threads (from {t})",
                    codec.name()
                ));
                return None;
            }
            if work.bytes < mb || work.pixels < mp {
                note(format!(
                    "auto: {} decoded on the CPU: {} KiB and {} Mpx to decode, under the GPU threshold ({} KiB and {} Mpx)",
                    codec.name(),
                    work.bytes >> 10,
                    work.pixels / 1_000_000,
                    mb >> 10,
                    mp / 1_000_000
                ));
                return None;
            }
            if cfg!(target_os = "macos") {
                vec![Backend::VideoToolbox]
            } else {
                vec![Backend::Nvdec, Backend::Vaapi]
            }
        }
        Mode::Nvdec => vec![Backend::Nvdec],
        Mode::Vaapi => vec![Backend::Vaapi],
        Mode::VideoToolbox => vec![Backend::VideoToolbox],
    };
    for b in order {
        match supports(b, codec, info, req) {
            Ok(()) => return Some(b),
            Err(e) => note(format!("{}: {e:#}", b.name())),
        }
    }
    if req.mode != Mode::Auto {
        note(format!(
            "-hwaccel {}: {} decoded on the CPU",
            match req.mode {
                Mode::Nvdec => "cuda",
                Mode::VideoToolbox => "videotoolbox",
                _ => "vaapi",
            },
            codec.name()
        ));
    }
    None
}

#[cfg(all(feature = "hwdec", any(target_os = "linux", windows)))]
fn supports(b: Backend, codec: Codec, info: &StreamInfo, req: &Request) -> Result<()> {
    match b {
        Backend::Nvdec => nvdec::supports(codec, info, req.device.as_deref()),
        #[cfg(target_os = "linux")]
        Backend::Vaapi => vaapi::supports(codec, info, req.device.as_deref()),
        #[cfg(not(target_os = "linux"))]
        Backend::Vaapi => bail!("VA-API is a Linux interface"),
        Backend::VideoToolbox => bail!("VideoToolbox is a macOS interface"),
    }
}

#[cfg(all(feature = "hwdec", target_os = "macos"))]
fn supports(b: Backend, codec: Codec, info: &StreamInfo, req: &Request) -> Result<()> {
    match b {
        Backend::VideoToolbox => videotoolbox::supports(codec, info, req.device.as_deref()),
        Backend::Nvdec => bail!("NVDEC is not available on macOS"),
        Backend::Vaapi => bail!("VA-API is a Linux interface"),
    }
}

/// Builds without the feature, and other platforms: the CPU, with a note.
#[cfg(not(all(feature = "hwdec", any(target_os = "linux", windows, target_os = "macos"))))]
fn supports(_b: Backend, _codec: Codec, _info: &StreamInfo, _req: &Request) -> Result<()> {
    if cfg!(feature = "hwdec") {
        bail!("hardware decoding is not wired up on this platform")
    }
    bail!("this build has no hardware decoding (cargo feature hwdec)")
}

/// A hardware decoder for this stream, or `None` (decode on the CPU). `out` asks for pictures of
/// that size (coded orientation, even numbers), scaled on the GPU before they are copied back.
#[cfg(all(feature = "hwdec", any(target_os = "linux", windows)))]
pub fn open(backend: Backend, codec: Codec, info: &StreamInfo, config: &[u8], req: &Request, out: Option<(u32, u32)>) -> Option<Box<dyn Decoder>> {
    let r: anyhow::Result<Box<dyn Decoder>> = match backend {
        Backend::Nvdec => nvdec::NvDec::new(codec, info, config, req.device.as_deref(), out).map(|d| Box::new(d) as Box<dyn Decoder>),
        #[cfg(target_os = "linux")]
        Backend::Vaapi => vaapi::open(codec, info, config, req.device.as_deref(), out),
        #[cfg(not(target_os = "linux"))]
        Backend::Vaapi => Err(anyhow::anyhow!("VA-API is a Linux interface")),
        Backend::VideoToolbox => Err(anyhow::anyhow!("VideoToolbox is a macOS interface")),
    };
    match r {
        Ok(d) => Some(d),
        Err(e) => {
            note(format!("{}: {e:#}", backend.name()));
            None
        }
    }
}

/// macOS: VideoToolbox. `out` is not used: the media engine hands back full pictures and the
/// CPU scales them (prescaling is an opt-in for NVDEC and VA-API).
#[cfg(all(feature = "hwdec", target_os = "macos"))]
pub fn open(backend: Backend, codec: Codec, info: &StreamInfo, config: &[u8], req: &Request, _out: Option<(u32, u32)>) -> Option<Box<dyn Decoder>> {
    let r: anyhow::Result<Box<dyn Decoder>> = match backend {
        Backend::VideoToolbox => videotoolbox::VtDec::new(codec, info, config, req.device.as_deref()).map(|d| Box::new(d) as Box<dyn Decoder>),
        b => Err(anyhow::anyhow!("{} is not available on macOS", b.name())),
    };
    match r {
        Ok(d) => Some(d),
        Err(e) => {
            note(format!("{}: {e:#}", backend.name()));
            None
        }
    }
}

#[cfg(not(all(feature = "hwdec", any(target_os = "linux", windows, target_os = "macos"))))]
pub fn open(_backend: Backend, _codec: Codec, _info: &StreamInfo, _config: &[u8], _req: &Request, _out: Option<(u32, u32)>) -> Option<Box<dyn Decoder>> {
    None
}

#[allow(dead_code)]
/// NV12 (or P016) planes copied from the GPU to 8-bit I420: chroma split, high bit depths
/// rounded the way the CPU decoders round them (`(v + 2) >> 2` for 10 bits). Rows are split
/// over threads: at 4K this is a few milliseconds of work per picture.
pub(crate) fn nv12_to_i420(
    src: &[u8],
    pitch: usize,
    w: usize,
    h: usize,
    uv_off: usize,
    high: bool,
    depth: u32,
    y: &mut Vec<u8>,
    u: &mut Vec<u8>,
    v: &mut Vec<u8>,
) {
    nv12_planes_to_i420(&src[..uv_off], pitch, &src[uv_off..], pitch, w, h, high, depth, y, u, v)
}

#[allow(dead_code)]
/// [`nv12_to_i420`] with the luma and the interleaved chroma plane apart, each with its pitch.
pub(crate) fn nv12_planes_to_i420(
    src: &[u8],
    pitch: usize,
    csrc: &[u8],
    cpitch: usize,
    w: usize,
    h: usize,
    high: bool,
    depth: u32,
    y: &mut Vec<u8>,
    u: &mut Vec<u8>,
    v: &mut Vec<u8>,
) {
    use rayon::prelude::*;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    const ROWS: usize = 64;
    if !high {
        y.par_chunks_mut(w * ROWS).enumerate().for_each(|(k, out)| {
            for (i, row) in out.chunks_mut(w).enumerate() {
                let r = k * ROWS + i;
                row.copy_from_slice(&src[r * pitch..r * pitch + w]);
            }
        });
        u.par_chunks_mut(cw * ROWS).zip(v.par_chunks_mut(cw * ROWS)).enumerate().for_each(|(k, (uo, vo))| {
            for (i, (ur, vr)) in uo.chunks_mut(cw).zip(vo.chunks_mut(cw)).enumerate() {
                let r = k * ROWS + i;
                let row = &csrc[r * cpitch..r * cpitch + 2 * cw];
                for x in 0..cw {
                    ur[x] = row[2 * x];
                    vr[x] = row[2 * x + 1];
                }
            }
        });
        return;
    }
    // 16-bit little endian, the value in the high bits.
    let shift = 16 - depth;
    let down = depth - 8;
    let round = 1u32 << (down - 1);
    let to8 = move |lo: u8, hi: u8| -> u8 { ((((u16::from_le_bytes([lo, hi]) >> shift) as u32 + round) >> down).min(255)) as u8 };
    y.par_chunks_mut(w * ROWS).enumerate().for_each(|(k, out)| {
        for (i, o) in out.chunks_mut(w).enumerate() {
            let r = k * ROWS + i;
            let row = &src[r * pitch..r * pitch + 2 * w];
            for x in 0..w {
                o[x] = to8(row[2 * x], row[2 * x + 1]);
            }
        }
    });
    u.par_chunks_mut(cw * ROWS).zip(v.par_chunks_mut(cw * ROWS)).enumerate().for_each(|(k, (uo, vo))| {
        for (i, (ur, vr)) in uo.chunks_mut(cw).zip(vo.chunks_mut(cw)).enumerate() {
            let r = k * ROWS + i;
            let row = &csrc[r * cpitch..r * cpitch + 4 * cw];
            for x in 0..cw {
                ur[x] = to8(row[4 * x], row[4 * x + 1]);
                vr[x] = to8(row[4 * x + 2], row[4 * x + 3]);
            }
        }
    });
}

#[allow(dead_code)]
/// P010/P016 planes copied from the GPU (16-bit little endian, the value in the high bits) to
/// the high bit depth planes the CPU decoders hand on ([`super::frame::Hi`], `depth`-bit
/// samples, nothing rounded) and, in the same pass, to their 8-bit version as
/// [`super::frame::Hi::to_yuv`] rounds it (`yuv`: y, u, v). Chroma split; rows are split over
/// threads as in [`nv12_planes_to_i420`].
pub(crate) fn p016_planes_to_hi(
    src: &[u8],
    pitch: usize,
    csrc: &[u8],
    cpitch: usize,
    w: usize,
    h: usize,
    depth: u32,
    hi: &mut [Vec<u16>; 3],
    yuv: [&mut Vec<u8>; 3],
) {
    use rayon::prelude::*;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let [hy, hu, hv] = hi;
    let [y, u, v] = yuv;
    hy.resize(w * h, 0);
    hu.resize(cw * ch, 0);
    hv.resize(cw * ch, 0);
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    const ROWS: usize = 64;
    let depth = depth.clamp(9, 16);
    let (shift, down) = (16 - depth, depth - 8);
    let round = 1u32 << (down - 1);
    let s16 = move |lo: u8, hi: u8| u16::from_le_bytes([lo, hi]) >> shift;
    let to8 = move |s: u16| ((s as u32 + round) >> down).min(255) as u8;
    // A row as samples: in place when it is 2-byte aligned (pinned and mapped GPU memory is),
    // so the loops vectorise; byte pairs otherwise.
    fn samples(row: &[u8]) -> Option<&[u16]> {
        // SAFETY: every bit pattern is a valid u16; only the aligned middle part is used.
        let (pre, mid, post) = unsafe { row.align_to::<u16>() };
        (cfg!(target_endian = "little") && pre.is_empty() && post.is_empty()).then_some(mid)
    }
    hy.par_chunks_mut(w * ROWS).zip(y.par_chunks_mut(w * ROWS)).enumerate().for_each(|(k, (ho, eo))| {
        for (i, (ho, eo)) in ho.chunks_mut(w).zip(eo.chunks_mut(w)).enumerate() {
            let r = k * ROWS + i;
            let row = &src[r * pitch..r * pitch + 2 * w];
            match samples(row) {
                Some(row) => {
                    for ((h, e), &s) in ho.iter_mut().zip(eo.iter_mut()).zip(row) {
                        let s = s >> shift;
                        (*h, *e) = (s, to8(s));
                    }
                }
                None => {
                    for ((h, e), b) in ho.iter_mut().zip(eo.iter_mut()).zip(row.chunks_exact(2)) {
                        let s = s16(b[0], b[1]);
                        (*h, *e) = (s, to8(s));
                    }
                }
            }
        }
    });
    let chroma = hu.par_chunks_mut(cw * ROWS).zip(hv.par_chunks_mut(cw * ROWS)).zip(u.par_chunks_mut(cw * ROWS).zip(v.par_chunks_mut(cw * ROWS)));
    chroma.enumerate().for_each(|(k, ((huo, hvo), (uo, vo)))| {
        for (i, ((hur, hvr), (ur, vr))) in huo.chunks_mut(cw).zip(hvo.chunks_mut(cw)).zip(uo.chunks_mut(cw).zip(vo.chunks_mut(cw))).enumerate() {
            let r = k * ROWS + i;
            let row = &csrc[r * cpitch..r * cpitch + 4 * cw];
            let mut put = |x: usize, a: u16, b: u16| (hur[x], hvr[x], ur[x], vr[x]) = (a, b, to8(a), to8(b));
            match samples(row) {
                Some(s) => s.chunks_exact(2).enumerate().for_each(|(x, s)| put(x, s[0] >> shift, s[1] >> shift)),
                None => row.chunks_exact(4).enumerate().for_each(|(x, b)| put(x, s16(b[0], b[1]), s16(b[2], b[3]))),
            }
        }
    });
}

#[allow(dead_code)]
/// Length-prefixed NAL units (MP4) to an Annex B byte stream, after `prefix` (parameter sets).
pub(crate) fn annexb(sample: &[u8], nal_len: usize, prefix: &[Vec<u8>], out: &mut Vec<u8>) {
    out.clear();
    for p in prefix {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(p);
    }
    let mut p = 0;
    while p + nal_len <= sample.len() {
        let n = sample[p..p + nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        p += nal_len;
        let end = (p + n).min(sample.len());
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&sample[p..end]);
        p = end;
    }
}

#[allow(dead_code)]
/// The frames of a VP9 packet: the frames of a superframe, or the packet itself.
pub(crate) fn vp9_frames(d: &[u8]) -> Vec<&[u8]> {
    if let Some(&m) = d.last() {
        if m & 0xe0 == 0xc0 {
            let n = (m & 7) as usize + 1;
            let mag = ((m >> 3) & 3) as usize + 1;
            let idx = 2 + mag * n;
            if d.len() >= idx && d[d.len() - idx] == m {
                let mut out = vec![];
                let mut p = 0usize;
                let mut q = d.len() - idx + 1;
                for _ in 0..n {
                    let sz = (0..mag).fold(0usize, |a, k| a | (d[q + k] as usize) << (8 * k));
                    q += mag;
                    if p + sz > d.len() - idx {
                        break;
                    }
                    out.push(&d[p..p + sz]);
                    p += sz;
                }
                return out;
            }
        }
    }
    vec![d]
}

#[allow(dead_code)]
/// Does this VP9 frame show a picture (`show_frame`, or `show_existing_frame`)?
pub(crate) fn vp9_shows(f: &[u8]) -> bool {
    let mut r = super::h264::Bits { b: f, p: 0 };
    let mut b = |n| r.bits(n).ok();
    (|| -> Option<bool> {
        if b(2)? != 2 {
            return Some(false);
        }
        let profile = b(1)? | (b(1)? << 1);
        if profile == 3 {
            b(1)?;
        }
        if b(1)? == 1 {
            return Some(true);
        }
        b(1)?; // frame_type
        Some(b(1)? == 1)
    })()
    .unwrap_or(false)
}

#[allow(dead_code)]
/// Does this packet show a picture? (codecs whose pictures come out in packet order)
pub(crate) fn shows(codec: Codec, d: &[u8]) -> bool {
    match codec {
        Codec::Vp9 => vp9_frames(d).iter().any(|f| vp9_shows(f)),
        Codec::Vp8 => d.first().is_some_and(|b| b & 0x10 != 0),
        // A temporal unit holds exactly one shown frame.
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hwaccel_names() {
        assert_eq!(Request::parse(Some("auto"), None).unwrap().mode, Mode::Auto);
        assert_eq!(Request::parse(Some("none"), None).unwrap().mode, Mode::Off);
        assert_eq!(Request::parse(Some("cuda"), Some("0")).unwrap(), Request { mode: Mode::Nvdec, device: Some("0".into()) });
        assert_eq!(Request::parse(Some("nvdec"), None).unwrap().mode, Mode::Nvdec);
        assert_eq!(Request::parse(Some("vaapi"), Some("/dev/dri/renderD128")).unwrap().mode, Mode::Vaapi);
        let vt = if cfg!(target_os = "macos") { Mode::VideoToolbox } else { Mode::Other("videotoolbox".into()) };
        assert_eq!(Request::parse(Some("videotoolbox"), None).unwrap().mode, vt);
        assert!(Request::parse(Some("frobnicate"), None).is_err());
    }

    #[test]
    fn auto_keeps_small_work_on_the_cpu() {
        let info = StreamInfo { width: 1280, height: 720, bit_depth: 8, chroma: 1, ..Default::default() };
        let req = Request::default();
        // A 20 KB UI capture: too little data for the GPU to win.
        assert_eq!(select(Codec::H264, &info, &req, Work { bytes: 20 << 10, pixels: 110_000_000, blind: false, scattered: false }), None);
        assert!(notes().iter().any(|n| n.starts_with("auto: h264 decoded on the CPU")));
        // Half a second of 4K VP9 (15 pictures): the CPU decoders are done first.
        assert_eq!(select(Codec::Vp9, &info, &req, Work { bytes: 4 << 20, pixels: 124_000_000, blind: false, scattered: false }), None);
        // VP8 with 4 decoder threads or more: the CPU, however long the clip (Linux, Windows).
        if !cfg!(target_os = "macos") && crate::media::decode::decode_threads() >= 4 && std::env::var_os("RETINA_HWDEC_MIN_PIXELS").is_none() {
            assert_eq!(select(Codec::Vp8, &info, &req, Work { bytes: 1 << 30, pixels: 1 << 40, blind: false, scattered: false }), None);
            assert!(notes().iter().any(|n| n.starts_with("auto: vp8 decoded on the CPU, faster")));
        }
        // VP9 likewise; AV1 and H.264 when nothing reads the pictures (from 8 and 16 threads).
        if !cfg!(target_os = "macos") && std::env::var_os("RETINA_HWDEC_MIN_PIXELS").is_none() {
            let threads = crate::media::decode::decode_threads();
            let big = Work { bytes: 1 << 30, pixels: 1 << 40, blind: false, scattered: false };
            assert_eq!(cpu_from_threads(Codec::Vp9, false, false, 921_600), Some(4));
            if threads >= 4 {
                assert_eq!(select(Codec::Vp9, &info, &req, big), None);
            }
            assert_eq!(cpu_from_threads(Codec::Av1, true, false, 921_600), Some(8));
            assert_eq!(cpu_from_threads(Codec::Av1, false, false, 921_600), None);
            assert_eq!(cpu_from_threads(Codec::H264, true, false, 921_600), Some(16));
            assert_eq!(cpu_from_threads(Codec::Hevc, true, false, 921_600), None);
            // Key frames only: the CPU, but for 4K HEVC on few threads.
            assert_eq!(select(Codec::Av1, &info, &req, Work { scattered: true, ..big }), None);
            assert_eq!(cpu_from_threads(Codec::Hevc, false, true, 921_600), Some(1));
            assert_eq!(cpu_from_threads(Codec::Hevc, false, true, 3840 * 2160), Some(6));
            if threads >= 8 {
                assert_eq!(select(Codec::Av1, &info, &req, Work { blind: true, ..big }), None);
                assert!(notes().iter().any(|n| n.starts_with("auto: av1 decoded on the CPU, faster")));
            }
        }
        // `none` never asks a GPU.
        let off = Request::parse(Some("none"), None).unwrap();
        assert_eq!(select(Codec::Av1, &info, &off, Work { bytes: 1 << 30, pixels: 1 << 40, blind: false, scattered: false }), None);
    }

    #[test]
    fn prescale_keeps_the_aspect_and_stays_under_the_source() {
        assert_eq!(prescale_by(3840, 2160, 320, 180, 3), Some((960, 540)));
        assert_eq!(prescale_by(1917, 1079, 320, 180, 3), Some((960, 540)));
        // Nothing to win when the source is not much bigger than three times the target.
        assert_eq!(prescale_by(1280, 720, 480, 270, 3), None);
        assert_eq!(prescale_by(0, 0, 320, 180, 3), None);
        // Off by default: the CPU scale from the full picture is FFmpeg's.
        if std::env::var_os("RETINA_HWDEC_PRESCALE").is_none() {
            assert_eq!(prescale(3840, 2160, 320, 180), None);
        }
    }
}
