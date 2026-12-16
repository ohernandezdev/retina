//! VideoToolbox (macOS): H.264, HEVC, VP9 and AV1 on the media engine, through a
//! `VTDecompressionSession` that must use the hardware (no software decoder: a stream the
//! engine cannot take goes to Retina's own CPU decoders, with a note).
//!
//! The frameworks are linked (they are part of every macOS); the two functions newer than the
//! oldest macOS the Intel build supports are looked up at run time.
//!
//! Samples go in as the container stores them (length-prefixed NAL units for H.264 and HEVC,
//! with the `avcC` / `hvcC` / `vpcC` / `av1C` record as the format's extension atom), several at
//! once (asynchronous decompression): the output callback only keeps the picture buffer and the
//! sample's tag; `decode` and `flush` copy the finished ones out (NV12 or P010 to 8-bit I420) on
//! the caller's thread, in decode order, which the caller reorders by tag.

use super::super::codec::{Codec, Decoder, StreamInfo};
use super::super::h264::Picture;
use anyhow::{anyhow, bail, Result};
use std::collections::{HashSet, VecDeque};
use std::ffi::{c_char, c_void, CStr};
use std::sync::{Condvar, Mutex};

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFIndex = isize;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const INVALID_TIME: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };

#[repr(C)]
struct CMSampleTimingInfo {
    duration: CMTime,
    pts: CMTime,
    dts: CMTime,
}

type OutputCallback =
    extern "C" fn(refcon: *mut c_void, frame_refcon: *mut c_void, status: OSStatus, flags: u32, image: CFTypeRef, pts: CMTime, duration: CMTime);

#[repr(C)]
struct OutputCallbackRecord {
    callback: OutputCallback,
    refcon: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFDictionaryCreateMutable(alloc: CFTypeRef, capacity: CFIndex, keys: *const c_void, values: *const c_void) -> CFTypeRef;
    fn CFDictionarySetValue(d: CFTypeRef, key: CFTypeRef, value: CFTypeRef);
    fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: CFIndex) -> CFTypeRef;
    fn CFNumberCreate(alloc: CFTypeRef, kind: CFIndex, value: *const c_void) -> CFTypeRef;
    fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const c_char, encoding: u32) -> CFTypeRef;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CFTypeRef;
    static kCMFormatDescriptionExtension_FullRangeVideo: CFTypeRef;
    fn CMVideoFormatDescriptionCreate(alloc: CFTypeRef, codec: u32, width: i32, height: i32, extensions: CFTypeRef, out: *mut CFTypeRef) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: CFTypeRef,
        block: *mut c_void,
        len: usize,
        block_alloc: CFTypeRef,
        source: *const c_void,
        offset: usize,
        data_len: usize,
        flags: u32,
        out: *mut CFTypeRef,
    ) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(src: *const c_void, dst: CFTypeRef, offset: usize, len: usize) -> OSStatus;
    fn CMSampleBufferCreateReady(
        alloc: CFTypeRef,
        data: CFTypeRef,
        format: CFTypeRef,
        samples: CFIndex,
        timings: CFIndex,
        timing: *const CMSampleTimingInfo,
        sizes: CFIndex,
        size: *const usize,
        out: *mut CFTypeRef,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: CFTypeRef;
    static kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: CFTypeRef;
    fn VTDecompressionSessionCreate(
        alloc: CFTypeRef,
        format: CFTypeRef,
        decoder_spec: CFTypeRef,
        image_attrs: CFTypeRef,
        callback: *const OutputCallbackRecord,
        out: *mut CFTypeRef,
    ) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(session: CFTypeRef, sample: CFTypeRef, flags: u32, frame_refcon: *mut c_void, info_out: *mut u32) -> OSStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: CFTypeRef) -> OSStatus;
    fn VTDecompressionSessionInvalidate(session: CFTypeRef);
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFTypeRef;
    fn CVPixelBufferRetain(b: CFTypeRef) -> CFTypeRef;
    fn CVPixelBufferRelease(b: CFTypeRef);
    fn CVPixelBufferLockBaseAddress(b: CFTypeRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(b: CFTypeRef, flags: u64) -> i32;
    fn CVPixelBufferGetPixelFormatType(b: CFTypeRef) -> u32;
    fn CVPixelBufferGetPlaneCount(b: CFTypeRef) -> usize;
    fn CVPixelBufferGetWidthOfPlane(b: CFTypeRef, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(b: CFTypeRef, plane: usize) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(b: CFTypeRef, plane: usize) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRowOfPlane(b: CFTypeRef, plane: usize) -> usize;
}

extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}
const NV12_VIDEO: u32 = fourcc(b"420v");
const NV12_FULL: u32 = fourcc(b"420f");
const P010_VIDEO: u32 = fourcc(b"x420");
const P010_FULL: u32 = fourcc(b"xf20");
const ASYNC: u32 = 1;
const DROPPED: u32 = 2;
const LOCK_READ_ONLY: u64 = 1;
const NUMBER_SINT32: CFIndex = 3;
const UTF8: u32 = 0x0800_0100;

fn codec_type(codec: Codec) -> Option<(u32, &'static CStr)> {
    Some(match codec {
        Codec::H264 => (fourcc(b"avc1"), c"avcC"),
        Codec::Hevc => (fourcc(b"hvc1"), c"hvcC"),
        Codec::Vp9 => (fourcc(b"vp09"), c"vpcC"),
        Codec::Av1 => (fourcc(b"av01"), c"av1C"),
        Codec::Vp8 | Codec::Ffv1 => return None,
    })
}

/// `VTIsHardwareDecodeSupported` (macOS 10.13+) and, for VP9, the supplemental decoder
/// (`VTRegisterSupplementalVideoDecoderIfAvailable`, macOS 11+), looked up at run time.
fn hardware_has(codec: Codec, ty: u32) -> Result<()> {
    // SAFETY: dlsym with NUL-terminated names; the pointers are called with their C signatures.
    unsafe {
        if codec == Codec::Vp9 {
            let reg = dlsym(RTLD_DEFAULT, c"VTRegisterSupplementalVideoDecoderIfAvailable".as_ptr());
            if reg.is_null() {
                bail!("this macOS has no VP9 decoder in VideoToolbox (macOS 11 or later)");
            }
            let reg: extern "C" fn(u32) = std::mem::transmute(reg);
            reg(ty);
        }
        let f = dlsym(RTLD_DEFAULT, c"VTIsHardwareDecodeSupported".as_ptr());
        if f.is_null() {
            bail!("this macOS cannot say whether the hardware decodes {} (macOS 10.13 or later)", codec.name());
        }
        let f: extern "C" fn(u32) -> u8 = std::mem::transmute(f);
        if f(ty) == 0 {
            bail!("this Mac has no {} hardware decoder", codec.name());
        }
    }
    Ok(())
}

static CAPS: Mutex<Vec<(Codec, Result<(), String>)>> = Mutex::new(Vec::new());

/// Can the media engine decode the stream? The codec is checked once per process; the
/// profile, depth and size only when the session is made (an error there also falls back).
pub fn supports(codec: Codec, info: &StreamInfo, device: Option<&str>) -> Result<()> {
    if let Some(d) = device {
        bail!("-hwaccel_device {d}: VideoToolbox has no device to choose");
    }
    let (ty, _) = codec_type(codec).ok_or_else(|| anyhow!("VideoToolbox has no {} decoder", codec.name()))?;
    if info.chroma != 1 {
        bail!("{}: only 4:2:0 is wired up", info.pix_fmt());
    }
    if info.bit_depth != 8 && info.bit_depth != 10 {
        bail!("{}-bit {} is not wired up", info.bit_depth, codec.name());
    }
    if let Some((_, r)) = CAPS.lock().unwrap().iter().find(|(c, _)| *c == codec) {
        return r.clone().map_err(|e| anyhow!("{e}"));
    }
    let r = hardware_has(codec, ty);
    CAPS.lock().unwrap().push((codec, r.as_ref().map(|_| ()).map_err(|e| format!("{e:#}"))));
    r
}

/// A CoreFoundation object released on drop.
struct Cf(CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: an object this module created (a +1 reference).
            unsafe { CFRelease(self.0) }
        }
    }
}

fn dict() -> Cf {
    // SAFETY: the standard CFType callbacks.
    Cf(unsafe {
        CFDictionaryCreateMutable(std::ptr::null(), 0, &kCFTypeDictionaryKeyCallBacks as *const u8 as _, &kCFTypeDictionaryValueCallBacks as *const u8 as _)
    })
}

fn number(v: i32) -> Cf {
    // SAFETY: reads one i32.
    Cf(unsafe { CFNumberCreate(std::ptr::null(), NUMBER_SINT32, &v as *const i32 as *const c_void) })
}

/// What the output callback shares with the decoder (boxed: its address is the refcon).
#[derive(Default)]
struct Shared {
    st: Mutex<Queue>,
    cv: Condvar,
}

#[derive(Default)]
struct Queue {
    /// Finished frames: (submission id, retained CVPixelBuffer, or null when dropped).
    done: VecDeque<(u64, usize)>,
    in_flight: usize,
    err: Option<String>,
}

extern "C" fn on_output(refcon: *mut c_void, frame_refcon: *mut c_void, status: OSStatus, flags: u32, image: CFTypeRef, _pts: CMTime, _dur: CMTime) {
    // SAFETY: `refcon` is the Shared box the decoder owns and keeps until the session is gone.
    let sh = unsafe { &*(refcon as *const Shared) };
    let mut q = sh.st.lock().unwrap();
    q.in_flight = q.in_flight.saturating_sub(1);
    let id = frame_refcon as u64;
    if status != 0 {
        q.err.get_or_insert(format!("VideoToolbox decode error {status}"));
    } else if image.is_null() || flags & DROPPED != 0 {
        q.done.push_back((id, 0));
    } else {
        // SAFETY: a valid image buffer; retained until it is copied out.
        unsafe { CVPixelBufferRetain(image) };
        q.done.push_back((id, image as usize));
    }
    drop(q);
    sh.cv.notify_all();
}

pub struct VtDec {
    session: Cf,
    format: Cf,
    shared: Box<Shared>,
    codec: Codec,
    depth: u32,
    width: usize,
    height: usize,
    /// Pictures decoded at once (`RETINA_VT_DEPTH`, 4 by default).
    max_in_flight: usize,
    only: Option<HashSet<u64>>,
    /// The frames in flight by submission id (VP9: one per frame of a superframe): the packet's
    /// tag and whether the frame's picture is shown.
    frames: std::collections::HashMap<u64, (u64, bool)>,
    next_id: u64,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    /// High bit depth pictures go out as their samples ([`Picture::hi`]), in these planes.
    high_out: bool,
    hi: [Vec<u16>; 3],
}

// SAFETY: the session and format are used from one thread at a time (the decoder's owner);
// the callback state is behind a mutex.
unsafe impl Send for VtDec {}

impl VtDec {
    pub fn new(codec: Codec, info: &StreamInfo, config: &[u8], device: Option<&str>) -> Result<VtDec> {
        supports(codec, info, device)?;
        let (ty, atom) = codec_type(codec).unwrap();
        // The codec configuration record as the sample description's extension atom.
        let atoms = dict();
        let ext = dict();
        // SAFETY: CF objects created here and released by `Cf`; the dictionaries retain what
        // they hold.
        let format = unsafe {
            let key = Cf(CFStringCreateWithCString(std::ptr::null(), atom.as_ptr(), UTF8));
            let data = Cf(CFDataCreate(std::ptr::null(), config.as_ptr(), config.len() as CFIndex));
            if !config.is_empty() {
                CFDictionarySetValue(atoms.0, key.0, data.0);
                CFDictionarySetValue(ext.0, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, atoms.0);
            }
            CFDictionarySetValue(ext.0, kCMFormatDescriptionExtension_FullRangeVideo, if info.full_range { kCFBooleanTrue } else { kCFBooleanFalse });
            let mut f: CFTypeRef = std::ptr::null();
            let s = CMVideoFormatDescriptionCreate(std::ptr::null(), ty, info.width as i32, info.height as i32, ext.0, &mut f);
            if s != 0 || f.is_null() {
                bail!("CMVideoFormatDescriptionCreate: error {s}");
            }
            Cf(f)
        };
        let spec = dict();
        let attrs = dict();
        let pix = match (info.bit_depth > 8, info.full_range) {
            (false, false) => NV12_VIDEO,
            (false, true) => NV12_FULL,
            (true, false) => P010_VIDEO,
            (true, true) => P010_FULL,
        };
        let pixn = number(pix as i32);
        // SAFETY: as above.
        unsafe {
            CFDictionarySetValue(spec.0, kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder, kCFBooleanTrue);
            CFDictionarySetValue(spec.0, kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder, kCFBooleanTrue);
            CFDictionarySetValue(attrs.0, kCVPixelBufferPixelFormatTypeKey, pixn.0);
        }
        let shared = Box::<Shared>::default();
        let rec = OutputCallbackRecord { callback: on_output, refcon: &*shared as *const Shared as *mut c_void };
        let mut session: CFTypeRef = std::ptr::null();
        // SAFETY: the record is copied by the call; the refcon stays valid while the session lives.
        let s = unsafe { VTDecompressionSessionCreate(std::ptr::null(), format.0, spec.0, attrs.0, &rec, &mut session) };
        if s != 0 || session.is_null() {
            bail!(
                "the hardware cannot decode this {} stream ({} {}x{} {}-bit): VTDecompressionSessionCreate error {s}",
                codec.name(),
                info.profile,
                info.width,
                info.height,
                info.bit_depth
            );
        }
        let max_in_flight = std::env::var("RETINA_VT_DEPTH").ok().and_then(|v| v.parse().ok()).unwrap_or(4usize).max(1);
        Ok(VtDec {
            session: Cf(session),
            format,
            shared,
            codec,
            depth: info.bit_depth,
            width: info.width as usize,
            height: info.height as usize,
            max_in_flight,
            only: None,
            frames: Default::default(),
            next_id: 0,
            y: vec![],
            u: vec![],
            v: vec![],
            high_out: false,
            hi: Default::default(),
        })
    }

    /// Submit one frame (`data` is copied: the decode is asynchronous).
    fn submit(&mut self, data: &[u8], tag: u64, shown: bool) -> Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        self.frames.insert(id, (tag, shown));
        // SAFETY: CoreMedia objects created and released here; the block buffer owns a copy.
        unsafe {
            let mut bb: CFTypeRef = std::ptr::null();
            let s = CMBlockBufferCreateWithMemoryBlock(
                std::ptr::null(),
                std::ptr::null_mut(),
                data.len(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                data.len(),
                1,
                &mut bb,
            );
            if s != 0 || bb.is_null() {
                bail!("CMBlockBufferCreateWithMemoryBlock: error {s}");
            }
            let bb = Cf(bb);
            let s = CMBlockBufferReplaceDataBytes(data.as_ptr() as *const c_void, bb.0, 0, data.len());
            if s != 0 {
                bail!("CMBlockBufferReplaceDataBytes: error {s}");
            }
            let timing = CMSampleTimingInfo { duration: INVALID_TIME, pts: CMTime { value: id as i64, timescale: 1, flags: 1, epoch: 0 }, dts: INVALID_TIME };
            let size = data.len();
            let mut sb: CFTypeRef = std::ptr::null();
            let s = CMSampleBufferCreateReady(std::ptr::null(), bb.0, self.format.0, 1, 1, &timing, 1, &size, &mut sb);
            if s != 0 || sb.is_null() {
                bail!("CMSampleBufferCreateReady: error {s}");
            }
            let sb = Cf(sb);
            self.shared.st.lock().unwrap().in_flight += 1;
            let mut info = 0u32;
            let s = VTDecompressionSessionDecodeFrame(self.session.0, sb.0, ASYNC, id as *mut c_void, &mut info);
            if s != 0 {
                // No callback comes for a frame the call refuses.
                let mut q = self.shared.st.lock().unwrap();
                q.in_flight = q.in_flight.saturating_sub(1);
                bail!("VTDecompressionSessionDecodeFrame: error {s}");
            }
        }
        Ok(())
    }

    /// Copy out the finished pictures; with `all`, wait for every frame in flight first.
    fn drain(&mut self, all: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        if all {
            // SAFETY: a live session.
            unsafe { VTDecompressionSessionWaitForAsynchronousFrames(self.session.0) };
        }
        loop {
            let (id, buf) = {
                let mut q = self.shared.st.lock().unwrap();
                while !all && q.done.is_empty() && q.err.is_none() && q.in_flight >= self.max_in_flight {
                    q = self.shared.cv.wait(q).unwrap();
                }
                if let Some(e) = q.err.take() {
                    release_all(&mut q.done);
                    bail!("{e}");
                }
                match q.done.pop_front() {
                    Some(x) => x,
                    None => return Ok(()),
                }
            };
            let buf = buf as CFTypeRef;
            let (tag, shown) = self.frames.remove(&id).unwrap_or((u64::MAX, false));
            if buf.is_null() {
                if shown {
                    bail!("VideoToolbox dropped the picture of sample {tag}");
                }
                continue;
            }
            let wanted = shown && self.only.as_ref().is_none_or(|o| o.contains(&tag));
            let r = if wanted { self.copy_out(buf, tag, out) } else { Ok(()) };
            // SAFETY: retained by the callback.
            unsafe { CVPixelBufferRelease(buf) };
            r?;
        }
    }

    fn copy_out(&mut self, buf: CFTypeRef, tag: u64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        // SAFETY: a retained pixel buffer, locked read-only while its planes are read.
        let (w, h, depth) = unsafe {
            let fmt = CVPixelBufferGetPixelFormatType(buf);
            let high = matches!(fmt, P010_VIDEO | P010_FULL);
            if !(high || matches!(fmt, NV12_VIDEO | NV12_FULL)) || CVPixelBufferGetPlaneCount(buf) != 2 {
                bail!("VideoToolbox returned pixel format {:?}", fmt.to_be_bytes().map(|b| b as char));
            }
            if CVPixelBufferLockBaseAddress(buf, LOCK_READ_ONLY) != 0 {
                bail!("CVPixelBufferLockBaseAddress failed");
            }
            let (bw, bh) = (CVPixelBufferGetWidthOfPlane(buf, 0), CVPixelBufferGetHeightOfPlane(buf, 0));
            // The stream's size; a bigger buffer (alignment) is cropped, a smaller one (a stream
            // that changes size) handed out as it is.
            let (w, h) = if bw >= self.width && bh >= self.height { (self.width, self.height) } else { (bw, bh) };
            let (yp, ys) = (CVPixelBufferGetBaseAddressOfPlane(buf, 0) as *const u8, CVPixelBufferGetBytesPerRowOfPlane(buf, 0));
            let (cp, cs) = (CVPixelBufferGetBaseAddressOfPlane(buf, 1) as *const u8, CVPixelBufferGetBytesPerRowOfPlane(buf, 1));
            let ch = CVPixelBufferGetHeightOfPlane(buf, 1);
            let bpp = if high { 2 } else { 1 };
            if yp.is_null() || cp.is_null() || ys < w * bpp || cs < w.div_ceil(2) * 2 * bpp || ch < h.div_ceil(2) {
                CVPixelBufferUnlockBaseAddress(buf, LOCK_READ_ONLY);
                bail!("VideoToolbox returned a {bw}x{bh} picture with strides {ys}/{cs}");
            }
            let ysrc = std::slice::from_raw_parts(yp, ys * (h - 1) + w * bpp);
            let csrc = std::slice::from_raw_parts(cp, cs * (h.div_ceil(2) - 1) + w.div_ceil(2) * 2 * bpp);
            let depth = if high { self.depth.max(9) } else { 8 };
            if high && self.high_out {
                super::p016_planes_to_hi(ysrc, ys, csrc, cs, w, h, depth, &mut self.hi, [&mut self.y, &mut self.u, &mut self.v]);
            } else {
                super::nv12_planes_to_i420(ysrc, ys, csrc, cs, w, h, high, depth, &mut self.y, &mut self.u, &mut self.v);
            }
            CVPixelBufferUnlockBaseAddress(buf, LOCK_READ_ONLY);
            (w, h, if high && self.high_out { depth } else { 8 })
        };
        let cw = w.div_ceil(2);
        if depth > 8 {
            let [hy, hu, hv] = &self.hi;
            let hi = crate::media::frame::Hi { y: hy, u: hu, v: hv, sy: w, suv: cw, depth };
            out(Picture { w, h, y: &self.y, u: &self.u, v: &self.v, sy: w, suv: cw, tag, hi: Some(hi) });
            return Ok(());
        }
        out(Picture { w, h, y: &self.y, u: &self.u, v: &self.v, sy: w, suv: cw, tag, hi: None });
        Ok(())
    }
}

fn release_all(q: &mut VecDeque<(u64, usize)>) {
    for (_, b) in q.drain(..) {
        if b != 0 {
            // SAFETY: retained by the callback.
            unsafe { CVPixelBufferRelease(b as CFTypeRef) };
        }
    }
}

impl Decoder for VtDec {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        match self.codec {
            // A superframe's frames one at a time; only a shown one is handed out (under the
            // packet's tag: a packet shows at most one picture).
            Codec::Vp9 => {
                let frames = super::vp9_frames(sample);
                let n = frames.len();
                for (i, f) in frames.into_iter().enumerate() {
                    self.submit(f, tag, i + 1 == n && super::vp9_shows(f))?;
                }
            }
            _ => self.submit(sample, tag, true)?,
        }
        self.drain(false, out)
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let r = self.drain(true, out);
        self.frames.clear();
        r
    }
    fn only(&mut self, tags: Option<HashSet<u64>>) {
        self.only = tags;
    }
    fn high(&mut self, on: bool) {
        self.high_out = on;
    }
}

impl Drop for VtDec {
    fn drop(&mut self) {
        // SAFETY: a live session: finish the frames in flight, then stop the callbacks before
        // the shared state goes.
        unsafe {
            VTDecompressionSessionWaitForAsynchronousFrames(self.session.0);
            VTDecompressionSessionInvalidate(self.session.0);
        }
        release_all(&mut self.shared.st.lock().unwrap().done);
    }
}
