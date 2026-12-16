//! NVDEC through the NVIDIA driver (`libcuda.so.1`, `libnvcuvid.so.1`), opened at run time.
//! The declarations below follow the MIT-licensed nv-codec-headers (Video Codec SDK 13 ABI);
//! `tests::layout` pins every size and offset used against the values a C compiler gives for
//! those headers.
//!
//! The driver's own bitstream parser (`cuvidCreateVideoParser`) reads H.264, HEVC, VP9 and AV1
//! and hands picture parameters straight to the decoder, so no codec syntax is parsed here.
//! Pictures are cropped and, on request, scaled by the decoder's output stage, then copied to
//! pinned host memory and split into I420.

use super::super::codec::{Codec, Decoder, StreamInfo};
use super::super::h264::Picture;
use super::dl::Lib;
use anyhow::{anyhow, bail, Result};
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::sync::{Mutex, OnceLock};

type CUresult = c_int;
type CUcontext = *mut c_void;
type CUdevice = c_int;
type CUdeviceptr = u64;
type CUvideoparser = *mut c_void;
type CUvideodecoder = *mut c_void;
type CUvideoctxlock = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct VideoFormat {
    codec: c_int,
    rate_num: c_uint,
    rate_den: c_uint,
    progressive: u8,
    luma_minus8: u8,
    chroma_minus8: u8,
    min_surfaces: u8,
    coded_width: c_uint,
    coded_height: c_uint,
    left: c_int,
    top: c_int,
    right: c_int,
    bottom: c_int,
    chroma_format: c_int,
    bitrate: c_uint,
    dar_x: c_int,
    dar_y: c_int,
    signal: [u8; 4],
    seqhdr_len: c_uint,
}

#[repr(C)]
pub(crate) struct ParserParams {
    codec: c_int,
    max_surfaces: c_uint,
    clock_rate: c_uint,
    error_threshold: c_uint,
    max_display_delay: c_uint,
    flags: c_uint,
    reserved1: [c_uint; 4],
    user: *mut c_void,
    on_sequence: Option<unsafe extern "C" fn(*mut c_void, *mut VideoFormat) -> c_int>,
    on_decode: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    on_display: Option<unsafe extern "C" fn(*mut c_void, *mut DispInfo) -> c_int>,
    on_op_point: *mut c_void,
    on_sei: *mut c_void,
    reserved2: [*mut c_void; 5],
    ext_info: *mut c_void,
}

#[repr(C)]
pub(crate) struct Packet {
    // `tcu_ulong` is C's `unsigned long`: 64 bits on Linux, 32 on Windows.
    flags: c_ulong,
    size: c_ulong,
    payload: *const u8,
    timestamp: i64,
}

#[repr(C)]
pub(crate) struct DispInfo {
    picture_index: c_int,
    progressive: c_int,
    top_field_first: c_int,
    repeat_first_field: c_int,
    timestamp: i64,
}

#[repr(C)]
pub(crate) struct CreateInfo {
    width: c_ulong,
    height: c_ulong,
    num_surfaces: c_ulong,
    codec: c_int,
    chroma: c_int,
    creation_flags: c_ulong,
    depth_minus8: c_ulong,
    intra_only: c_ulong,
    max_width: c_ulong,
    max_height: c_ulong,
    reserved1: c_ulong,
    display_area: [i16; 4],
    output_format: c_int,
    deinterlace: c_int,
    target_width: c_ulong,
    target_height: c_ulong,
    num_output_surfaces: c_ulong,
    lock: CUvideoctxlock,
    target_rect: [i16; 4],
    histogram: c_ulong,
    features: c_ulong,
    reserved2: [c_ulong; 3],
}

#[repr(C)]
pub(crate) struct ProcParams {
    progressive: c_int,
    second_field: c_int,
    top_field_first: c_int,
    unpaired_field: c_int,
    reserved_flags: c_uint,
    reserved_zero: c_uint,
    raw_input: u64,
    raw_input_pitch: c_uint,
    raw_input_format: c_uint,
    raw_output: u64,
    raw_output_pitch: c_uint,
    reserved1: c_uint,
    stream: *mut c_void,
    reserved: [c_uint; 46],
    histogram: *mut u64,
    ext: *mut c_void,
}

#[repr(C)]
pub(crate) struct Caps {
    codec: c_int,
    chroma: c_int,
    depth_minus8: c_uint,
    reserved1: [c_uint; 3],
    supported: u8,
    num_nvdecs: u8,
    output_mask: u16,
    max_width: c_uint,
    max_height: c_uint,
    max_mb: c_uint,
    min_width: u16,
    min_height: u16,
    rest: [u8; 44],
}

#[repr(C)]
pub(crate) struct Memcpy2D {
    src_x: usize,
    src_y: usize,
    src_type: c_uint,
    src_host: *const c_void,
    src_device: CUdeviceptr,
    src_array: *mut c_void,
    src_pitch: usize,
    dst_x: usize,
    dst_y: usize,
    dst_type: c_uint,
    dst_host: *mut c_void,
    dst_device: CUdeviceptr,
    dst_array: *mut c_void,
    dst_pitch: usize,
    width: usize,
    height: usize,
}

const PKT_ENDOFSTREAM: c_ulong = 1;
const PKT_TIMESTAMP: c_ulong = 2;
const PKT_ENDOFPICTURE: c_ulong = 8;
const MEMORYTYPE_HOST: c_uint = 1;
const MEMORYTYPE_DEVICE: c_uint = 2;
const CTX_SCHED_BLOCKING_SYNC: c_uint = 4;

struct Api {
    _cuda: Lib,
    _cuvid: Lib,
    cu_init: unsafe extern "C" fn(c_uint) -> CUresult,
    cu_device_get: unsafe extern "C" fn(*mut CUdevice, c_int) -> CUresult,
    cu_device_get_name: unsafe extern "C" fn(*mut c_char, c_int, CUdevice) -> CUresult,
    cu_primary_set_flags: unsafe extern "C" fn(CUdevice, c_uint) -> CUresult,
    cu_primary_retain: unsafe extern "C" fn(*mut CUcontext, CUdevice) -> CUresult,
    cu_push: unsafe extern "C" fn(CUcontext) -> CUresult,
    cu_pop: unsafe extern "C" fn(*mut CUcontext) -> CUresult,
    cu_memcpy2d: unsafe extern "C" fn(*const Memcpy2D) -> CUresult,
    cu_alloc_host: unsafe extern "C" fn(*mut *mut c_void, usize) -> CUresult,
    cu_free_host: unsafe extern "C" fn(*mut c_void) -> CUresult,
    cu_mem_info: unsafe extern "C" fn(*mut usize, *mut usize) -> CUresult,
    cu_error_name: unsafe extern "C" fn(CUresult, *mut *const c_char) -> CUresult,
    create_parser: unsafe extern "C" fn(*mut CUvideoparser, *mut ParserParams) -> CUresult,
    parse: unsafe extern "C" fn(CUvideoparser, *mut Packet) -> CUresult,
    destroy_parser: unsafe extern "C" fn(CUvideoparser) -> CUresult,
    get_caps: unsafe extern "C" fn(*mut Caps) -> CUresult,
    create_decoder: unsafe extern "C" fn(*mut CUvideodecoder, *mut CreateInfo) -> CUresult,
    destroy_decoder: unsafe extern "C" fn(CUvideodecoder) -> CUresult,
    decode_picture: unsafe extern "C" fn(CUvideodecoder, *mut c_void) -> CUresult,
    map: unsafe extern "C" fn(CUvideodecoder, c_int, *mut u64, *mut c_uint, *mut ProcParams) -> CUresult,
    unmap: unsafe extern "C" fn(CUvideodecoder, u64) -> CUresult,
    lock_create: unsafe extern "C" fn(*mut CUvideoctxlock, CUcontext) -> CUresult,
}

struct Device {
    api: Api,
    ctx: CUcontext,
    lock: CUvideoctxlock,
    name: String,
}

// SAFETY: the CUDA primary context and the context lock are meant to be shared by threads.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

static DEVICE: OnceLock<Result<Device, String>> = OnceLock::new();
/// The CUDA device the first decoder asked for (one device per process).
static ORDINAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

fn device() -> Result<&'static Device> {
    DEVICE.get_or_init(|| load().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

fn load() -> Result<Device> {
    // The driver installs them (System32 on Windows).
    let (cuda, cuvid) = if cfg!(windows) {
        (Lib::open(&["nvcuda.dll"])?, Lib::open(&["nvcuvid.dll"])?)
    } else {
        (Lib::open(&["libcuda.so.1", "libcuda.so"])?, Lib::open(&["libnvcuvid.so.1", "libnvcuvid.so"])?)
    };
    // SAFETY: the types are the C prototypes of these driver entry points.
    let api = unsafe {
        Api {
            cu_init: cuda.sym("cuInit")?,
            cu_device_get: cuda.sym("cuDeviceGet")?,
            cu_device_get_name: cuda.sym("cuDeviceGetName")?,
            cu_primary_set_flags: cuda.sym("cuDevicePrimaryCtxSetFlags_v2").or_else(|_| cuda.sym("cuDevicePrimaryCtxSetFlags"))?,
            cu_primary_retain: cuda.sym("cuDevicePrimaryCtxRetain")?,
            cu_push: cuda.sym("cuCtxPushCurrent_v2")?,
            cu_pop: cuda.sym("cuCtxPopCurrent_v2")?,
            cu_memcpy2d: cuda.sym("cuMemcpy2D_v2")?,
            cu_alloc_host: cuda.sym("cuMemAllocHost_v2")?,
            cu_free_host: cuda.sym("cuMemFreeHost")?,
            cu_mem_info: cuda.sym("cuMemGetInfo_v2")?,
            cu_error_name: cuda.sym("cuGetErrorName")?,
            create_parser: cuvid.sym("cuvidCreateVideoParser")?,
            parse: cuvid.sym("cuvidParseVideoData")?,
            destroy_parser: cuvid.sym("cuvidDestroyVideoParser")?,
            get_caps: cuvid.sym("cuvidGetDecoderCaps")?,
            create_decoder: cuvid.sym("cuvidCreateDecoder")?,
            destroy_decoder: cuvid.sym("cuvidDestroyDecoder")?,
            decode_picture: cuvid.sym("cuvidDecodePicture")?,
            map: cuvid.sym("cuvidMapVideoFrame64")?,
            unmap: cuvid.sym("cuvidUnmapVideoFrame64")?,
            lock_create: cuvid.sym("cuvidCtxLockCreate")?,
            _cuda: cuda,
            _cuvid: cuvid,
        }
    };
    let ck = |r: CUresult, what: &str| -> Result<()> {
        if r != 0 {
            let mut s: *const c_char = std::ptr::null();
            // SAFETY: cuGetErrorName writes a static string pointer.
            unsafe { (api.cu_error_name)(r, &mut s) };
            let name = if s.is_null() { format!("error {r}") } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() };
            bail!("{what}: {name}");
        }
        Ok(())
    };
    // SAFETY: plain driver calls with valid out pointers.
    unsafe {
        ck((api.cu_init)(0), "cuInit")?;
        let mut dev = 0;
        let ordinal = ORDINAL.load(std::sync::atomic::Ordering::Relaxed);
        ck((api.cu_device_get)(&mut dev, ordinal), "cuDeviceGet")?;
        let mut name = [0 as c_char; 128];
        (api.cu_device_get_name)(name.as_mut_ptr(), 128, dev);
        let name = CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned();
        // Block instead of spinning while waiting for the GPU (CPU time is part of what is measured).
        // Fails harmlessly when another library already activated the primary context.
        (api.cu_primary_set_flags)(dev, CTX_SCHED_BLOCKING_SYNC);
        let mut ctx = std::ptr::null_mut();
        ck((api.cu_primary_retain)(&mut ctx, dev), "cuDevicePrimaryCtxRetain")?;
        let mut lock = std::ptr::null_mut();
        ck((api.lock_create)(&mut lock, ctx), "cuvidCtxLockCreate")?;
        Ok(Device { api, ctx, lock, name })
    }
}

impl Device {
    fn ck(&self, r: CUresult, what: &str) -> Result<()> {
        if r != 0 {
            let mut s: *const c_char = std::ptr::null();
            // SAFETY: cuGetErrorName writes a static string pointer.
            unsafe { (self.api.cu_error_name)(r, &mut s) };
            let name = if s.is_null() { format!("error {r}") } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() };
            bail!("{what}: {name}");
        }
        Ok(())
    }
    /// Run `f` with the context current on this thread.
    fn with<T>(&self, f: impl FnOnce() -> T) -> T {
        // SAFETY: push/pop of the retained primary context.
        unsafe { (self.api.cu_push)(self.ctx) };
        let r = f();
        let mut old = std::ptr::null_mut();
        unsafe { (self.api.cu_pop)(&mut old) };
        r
    }
    /// (free, total) device memory, bytes.
    pub fn mem(&self) -> (usize, usize) {
        let (mut free, mut total) = (0, 0);
        // SAFETY: valid out pointers, context current.
        self.with(|| unsafe { (self.api.cu_mem_info)(&mut free, &mut total) });
        (free, total)
    }
}

pub fn cuda_codec(c: Codec) -> Option<c_int> {
    Some(match c {
        Codec::H264 => 4,
        Codec::Hevc => 8,
        Codec::Vp8 => 9,
        Codec::Vp9 => 10,
        Codec::Av1 => 11,
        Codec::Ffv1 => return None,
    })
}

static CAPS: Mutex<Vec<((c_int, u32, u32), Result<(), String>)>> = Mutex::new(Vec::new());

/// Can this GPU decode the stream? Loads the driver on first use.
/// Video memory a decoder of this stream takes, about: its decode surfaces (a stream needs up to
/// 17 at 4:2:0) and two output surfaces, with the driver's overhead (measured 1.4x).
pub fn need(info: &StreamInfo) -> u64 {
    let frame = (info.width as u64 * info.height as u64 * 3 / 2) << (info.bit_depth > 8) as u64;
    frame * 19 * 14 / 10
}

/// Can this GPU decode the stream? Checks free video memory with NVML first (a CUDA context
/// costs about 200 MB: a GPU that others have filled is not touched), then loads the driver.
pub fn supports(codec: Codec, info: &StreamInfo, device_name: Option<&str>) -> Result<()> {
    let ordinal: u32 = match device_name {
        Some(d) => d.parse().map_err(|_| anyhow!("-hwaccel_device {d}: a CUDA device number is expected"))?,
        None => std::env::var("RETINA_HWDEC_CUDA_DEVICE").ok().and_then(|s| s.parse().ok()).unwrap_or(0),
    };
    if DEVICE.get().is_none() {
        let (free, _) = super::nvml::memory(ordinal)?;
        let ctx = 256u64 << 20;
        let want = need(info) + ctx + vram_reserve() as u64;
        if free < want {
            bail!(
                "not enough free video memory: {} MiB free, a {}x{} decoder needs about {} MiB with the context and {} MiB stay free for other programs",
                free >> 20,
                info.width,
                info.height,
                (need(info) + ctx) >> 20,
                vram_reserve() >> 20
            );
        }
        ORDINAL.store(ordinal as i32, std::sync::atomic::Ordering::Relaxed);
    }
    let dev = device()?;
    let c = cuda_codec(codec).ok_or_else(|| anyhow!("no NVDEC codec for {}", codec.name()))?;
    if info.chroma != 1 {
        bail!("{} {}: only 4:2:0 is wired up", dev.name, info.pix_fmt());
    }
    let key = (c, info.bit_depth, info.chroma);
    if let Some((_, r)) = CAPS.lock().unwrap().iter().find(|(k, _)| *k == key) {
        return r.clone().map_err(|e| anyhow!("{e}"));
    }
    let r = (|| -> Result<()> {
        // SAFETY: Caps is plain data; the driver fills it.
        let mut caps: Caps = unsafe { std::mem::zeroed() };
        caps.codec = c;
        caps.chroma = info.chroma as c_int;
        caps.depth_minus8 = info.bit_depth.saturating_sub(8);
        dev.ck(dev.with(|| unsafe { (dev.api.get_caps)(&mut caps) }), "cuvidGetDecoderCaps")?;
        if caps.supported == 0 {
            bail!("{} cannot decode {} {}-bit", dev.name, codec.name(), info.bit_depth);
        }
        if info.width > caps.max_width || info.height > caps.max_height || info.width < caps.min_width as u32 || info.height < caps.min_height as u32 {
            bail!(
                "{} decodes {} from {}x{} to {}x{}, not {}x{}",
                dev.name,
                codec.name(),
                caps.min_width,
                caps.min_height,
                caps.max_width,
                caps.max_height,
                info.width,
                info.height
            );
        }
        Ok(())
    })();
    CAPS.lock().unwrap().push((key, r.as_ref().map(|_| ()).map_err(|e| format!("{e:#}"))));
    r
}

/// Video memory left free for the other programs on the GPU.
fn vram_reserve() -> usize {
    std::env::var("RETINA_HWDEC_VRAM_RESERVE_MIB").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(256) << 20
}

/// What the callbacks share with [`NvDec`]: boxed, so its address is stable.
struct State {
    dev: &'static Device,
    decoder: CUvideodecoder,
    /// The format the decoder was made for: (coded w, h, display area, depth, out w, h).
    made_for: Option<(u32, u32, [i32; 4], u32, u32, u32)>,
    want_out: Option<(u32, u32)>,
    out_w: usize,
    /// The size handed out: the output size, or the display area when it was widened.
    crop: (usize, usize),
    out_h: usize,
    depth: u32,
    host: *mut c_void,
    host_len: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    /// High bit depth pictures go out as their samples ([`Picture::hi`]), in these planes.
    high_out: bool,
    hi: [Vec<u16>; 3],
    out: Option<*mut (dyn FnMut(Picture<'_>) + 'static)>,
    err: Option<anyhow::Error>,
    /// Bytes of video memory the decoder took, as the driver reported free memory before and after.
    pub vram: usize,
    /// Counted in [`BUDGET`].
    counted: bool,
    /// Tags of the pictures to copy back (`None`: all).
    only: Option<std::collections::HashSet<u64>>,
    /// Presentation time -> tag. The parser hands the packet timestamps back sorted, as if they
    /// were presentation times, so it is given presentation times and they are mapped back.
    tags: std::collections::HashMap<i64, u64>,
    /// VP8, VP9, AV1: pictures come out in packet order, one per packet that shows one. The
    /// parser's timestamps are not used for them: around a VP9 superframe (a hidden frame and
    /// a shown one) it hands each picture the timestamp of the packet before.
    fifo: Option<std::collections::VecDeque<u64>>,
}

/// Decoders of this process holding video memory, and a signal when one goes away.
static BUDGET: (Mutex<usize>, std::sync::Condvar) = (Mutex::new(0), std::sync::Condvar::new());

fn release(st: &mut State) {
    if std::mem::take(&mut st.counted) {
        *BUDGET.0.lock().unwrap() -= 1;
        BUDGET.1.notify_all();
    }
}

pub struct NvDec {
    st: Box<State>,
    parser: CUvideoparser,
    codec: Codec,
    nal_len: usize,
    params: Vec<Vec<u8>>,
    buf: Vec<u8>,
}

impl NvDec {
    pub fn new(codec: Codec, info: &StreamInfo, config: &[u8], device_name: Option<&str>, out: Option<(u32, u32)>) -> Result<NvDec> {
        supports(codec, info, device_name)?;
        let dev = device()?;
        let (nal_len, params) = match codec {
            Codec::H264 => {
                let c = super::super::h264::parse_avcc(config)?;
                (c.nal_len, c.sps.into_iter().chain(c.pps).collect())
            }
            Codec::Hevc => {
                let c = super::super::hevc::parse_hvcc(config).unwrap_or(super::super::hevc::HvcConfig { nal_len: info.nal_len, nals: vec![] });
                (c.nal_len, c.nals)
            }
            // av1C carries the sequence header after its 4-byte header.
            Codec::Av1 => (0, if config.len() > 4 { vec![config[4..].to_vec()] } else { vec![] }),
            _ => (0, vec![]),
        };
        let st = Box::new(State {
            dev,
            decoder: std::ptr::null_mut(),
            made_for: None,
            want_out: out.map(|(w, h)| (w.max(2) & !1, h.max(2) & !1)),
            out_w: 0,
            crop: (0, 0),
            out_h: 0,
            depth: info.bit_depth,
            host: std::ptr::null_mut(),
            host_len: 0,
            y: vec![],
            u: vec![],
            v: vec![],
            high_out: false,
            hi: Default::default(),
            out: None,
            err: None,
            vram: 0,
            counted: false,
            only: None,
            tags: Default::default(),
            fifo: (!matches!(codec, Codec::H264 | Codec::Hevc)).then(Default::default),
        });
        let mut d = NvDec { st, parser: std::ptr::null_mut(), codec, nal_len, params, buf: vec![] };
        let mut pp = ParserParams {
            codec: cuda_codec(codec).unwrap(),
            max_surfaces: 1,
            clock_rate: 0,
            error_threshold: 100,
            max_display_delay: std::env::var("RETINA_HWDEC_DELAY").ok().and_then(|s| s.parse().ok()).unwrap_or(2),
            flags: 0,
            reserved1: [0; 4],
            user: &mut *d.st as *mut State as *mut c_void,
            on_sequence: Some(on_sequence),
            on_decode: Some(on_decode),
            on_display: Some(on_display),
            on_op_point: std::ptr::null_mut(),
            on_sei: std::ptr::null_mut(),
            reserved2: [std::ptr::null_mut(); 5],
            ext_info: std::ptr::null_mut(),
        };
        // SAFETY: the parameters live for the call; `user` points into the box `d` owns.
        dev.ck(dev.with(|| unsafe { (dev.api.create_parser)(&mut d.parser, &mut pp) }), "cuvidCreateVideoParser")?;
        Ok(d)
    }

    /// Video memory the decoder holds (bytes), once it has been made.
    pub fn vram(&self) -> usize {
        self.st.vram
    }

    fn feed(&mut self, data: *const u8, len: usize, flags: c_ulong, ts: i64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        // SAFETY: the callbacks only run during the parse call below, while `out` is alive; the
        // lifetime is erased to store the pointer and cleared before returning.
        let out: *mut (dyn FnMut(Picture<'_>) + '_) = out;
        self.st.out = Some(unsafe { std::mem::transmute::<*mut (dyn FnMut(Picture<'_>) + '_), *mut (dyn FnMut(Picture<'_>) + 'static)>(out) });
        let mut pkt = Packet { flags, size: len as c_ulong, payload: data, timestamp: ts };
        let dev = self.st.dev;
        let parser = self.parser;
        let r = dev.with(|| unsafe { (dev.api.parse)(parser, &mut pkt) });
        self.st.out = None;
        if let Some(e) = self.st.err.take() {
            return Err(e);
        }
        dev.ck(r, "cuvidParseVideoData")
    }
}

impl Decoder for NvDec {
    fn decode(&mut self, sample: &[u8], tag: u64, order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        match self.st.fifo.as_mut() {
            Some(q) => {
                if super::shows(self.codec, sample) {
                    q.push_back(tag);
                }
            }
            None => {
                self.st.tags.insert(order, tag);
            }
        }
        let mut buf = std::mem::take(&mut self.buf);
        let data: &[u8] = match self.codec {
            Codec::H264 | Codec::Hevc => {
                super::annexb(sample, self.nal_len, if first { &self.params } else { &[] }, &mut buf);
                &buf
            }
            Codec::Av1 if first && !self.params.is_empty() => {
                buf.clear();
                buf.extend_from_slice(&self.params[0]);
                buf.extend_from_slice(sample);
                &buf
            }
            _ => sample,
        };
        let r = self.feed(data.as_ptr(), data.len(), PKT_TIMESTAMP | PKT_ENDOFPICTURE, order, out);
        self.buf = buf;
        r
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let r = self.feed(std::ptr::null(), 0, PKT_ENDOFSTREAM, 0, out);
        if std::env::var_os("RETINA_HWDEC_TRACE").is_some() {
            eprintln!("flush: {r:?} pending tags {:?}", self.st.tags);
        }
        r
    }
    fn only(&mut self, tags: Option<std::collections::HashSet<u64>>) {
        self.st.only = tags;
    }
    fn high(&mut self, on: bool) {
        self.st.high_out = on;
    }
}

impl Drop for NvDec {
    fn drop(&mut self) {
        let dev = self.st.dev;
        let (parser, decoder, host) = (self.parser, self.st.decoder, self.st.host);
        // SAFETY: handles this decoder created; destroyed once.
        dev.with(|| unsafe {
            if !parser.is_null() {
                (dev.api.destroy_parser)(parser);
            }
            if !decoder.is_null() {
                (dev.api.destroy_decoder)(decoder);
            }
            if !host.is_null() {
                (dev.api.cu_free_host)(host);
            }
        });
        release(&mut self.st);
    }
}

/// Run a callback body, catching a panic: unwinding out of an `extern "C"` function aborts the
/// process. The panic becomes the decoder's error (and the frame reader falls back to the CPU).
unsafe fn guarded(user: *mut c_void, fail: c_int, f: impl FnOnce(&mut State) -> c_int) -> c_int {
    let st = user as *mut State;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut *st))) {
        Ok(r) => r,
        Err(p) => {
            let what = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into());
            (*st).err = Some(anyhow!("panic in an NVDEC callback: {what}"));
            fail
        }
    }
}

unsafe extern "C" fn on_sequence(user: *mut c_void, f: *mut VideoFormat) -> c_int {
    let f = *f;
    guarded(user, 0, |st| sequence_cb(st, &f))
}

fn sequence_cb(st: &mut State, f: &VideoFormat) -> c_int {
    match sequence(st, f) {
        Ok(n) => n,
        Err(e) => {
            st.err = Some(e);
            0
        }
    }
}

fn sequence(st: &mut State, f: &VideoFormat) -> Result<c_int> {
    let dev = st.dev;
    let area = [f.left, f.top, f.right, f.bottom];
    if std::env::var_os("RETINA_HWDEC_TRACE").is_some() {
        eprintln!("sequence: coded {}x{} area {area:?} depth {} min surfaces {}", f.coded_width, f.coded_height, 8 + f.luma_minus8, f.min_surfaces);
    }
    let (dw, dh) = ((f.right - f.left).max(2) as u32, (f.bottom - f.top).max(2) as u32);
    // The output stage scales unless the output is the display area, and it wants even sizes:
    // an odd display area is widened by a pixel of the decoded surface's padding, decoded at
    // an even size, and cropped back after the copy.
    let (ew, eh) = ((dw + 1) & !1, (dh + 1) & !1);
    let (ow, oh) = st.want_out.unwrap_or((ew, eh));
    let (cw_, ch_) = if st.want_out.is_some() { (ow, oh) } else { (dw, dh) };
    let depth = 8 + f.luma_minus8 as u32;
    let key = (f.coded_width, f.coded_height, area, depth, ow, oh);
    let surfaces = (f.min_surfaces as u32 + std::env::var("RETINA_HWDEC_EXTRA_SURFACES").ok().and_then(|s| s.parse().ok()).unwrap_or(0)).max(1);
    if st.made_for == Some(key) {
        return Ok(surfaces as c_int);
    }
    if f.chroma_format != 1 {
        bail!("chroma format {} is not wired up", f.chroma_format);
    }
    if !st.decoder.is_null() {
        // SAFETY: the decoder this state made.
        unsafe { (dev.api.destroy_decoder)(st.decoder) };
        st.decoder = std::ptr::null_mut();
        release(st);
    }
    let high = depth > 8;
    let frame = (f.coded_width as usize * f.coded_height as usize * 3 / 2) << high as usize;
    // Surfaces sized to what is free: two output surfaces (one is copied while the next is
    // written), one when memory is short; the decode surfaces are the stream's minimum.
    let out_frame = (ow as usize * oh as usize * 3 / 2) << high as usize;
    let need_for = |outs: usize| (frame * surfaces as usize + out_frame * outs) * 14 / 10;
    let mut outs = 2usize;
    let mut free = 0usize;
    let mut total = 0usize;
    // Decoders of this process are made one at a time; one that does not fit waits while
    // another one of ours holds memory (it is freed when that one's run ends).
    let mut live = BUDGET.0.lock().unwrap();
    let t0 = std::time::Instant::now();
    loop {
        // SAFETY: valid out pointers; the context is current (pushed by the caller).
        unsafe { (dev.api.cu_mem_info)(&mut free, &mut total) };
        if free >= need_for(2) + vram_reserve() {
            break;
        }
        if free >= need_for(1) + vram_reserve() {
            outs = 1;
            break;
        }
        if *live == 0 || t0.elapsed().as_secs() > 120 {
            bail!(
                "not enough free video memory on {}: {} MiB free, the decoder needs about {} MiB and {} MiB are kept for other programs",
                dev.name,
                free >> 20,
                need_for(1) >> 20,
                vram_reserve() >> 20
            );
        }
        live = BUDGET.1.wait_timeout(live, std::time::Duration::from_millis(500)).unwrap().0;
    }
    let mut ci = CreateInfo {
        // The coded size as the parser gives it (widening it makes AV1 rescale); only the
        // display area is widened.
        width: f.coded_width as c_ulong,
        height: f.coded_height as c_ulong,
        num_surfaces: surfaces as c_ulong,
        codec: f.codec,
        chroma: f.chroma_format,
        creation_flags: 4, // cudaVideoCreate_PreferCUVID
        depth_minus8: f.luma_minus8 as c_ulong,
        intra_only: 0,
        max_width: 0,
        max_height: 0,
        reserved1: 0,
        display_area: [f.left as i16, f.top as i16, (f.left as u32 + ew) as i16, (f.top as u32 + eh) as i16],
        output_format: if high { 1 } else { 0 },
        deinterlace: if f.progressive != 0 { 0 } else { 2 },
        target_width: ow as c_ulong,
        target_height: oh as c_ulong,
        num_output_surfaces: outs as c_ulong,
        lock: dev.lock,
        target_rect: [0; 4],
        histogram: 0,
        features: 0,
        reserved2: [0; 3],
    };
    // SAFETY: the create info lives for the call.
    dev.ck(unsafe { (dev.api.create_decoder)(&mut st.decoder, &mut ci) }, "cuvidCreateDecoder")?;
    *live += 1;
    st.counted = true;
    drop(live);
    let mut after = 0usize;
    unsafe { (dev.api.cu_mem_info)(&mut after, &mut total) };
    st.vram = free.saturating_sub(after);
    VRAM_PEAK.fetch_max(st.vram, std::sync::atomic::Ordering::Relaxed);
    st.made_for = Some(key);
    st.out_w = ow as usize;
    st.out_h = oh as usize;
    st.crop = (cw_ as usize, ch_ as usize);
    st.depth = depth;
    Ok(surfaces as c_int)
}

/// The most video memory one decoder took in this process, bytes.
pub static VRAM_PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// (free, total) video memory, bytes, when the driver loaded.
pub fn mem() -> Option<(usize, usize)> {
    device().ok().map(|d| d.mem())
}

unsafe extern "C" fn on_decode(user: *mut c_void, pic: *mut c_void) -> c_int {
    guarded(user, 0, |st| decode_cb(st, pic))
}

fn decode_cb(st: &mut State, pic: *mut c_void) -> c_int {
    if st.decoder.is_null() {
        return 0;
    }
    // SAFETY: the picture parameters the parser handed over, on the decoder this state made.
    let r = unsafe { (st.dev.api.decode_picture)(st.decoder, pic) };
    if r != 0 {
        st.err = Some(st.dev.ck(r, "cuvidDecodePicture").unwrap_err());
        return 0;
    }
    1
}

unsafe extern "C" fn on_display(user: *mut c_void, d: *mut DispInfo) -> c_int {
    if d.is_null() {
        return 1;
    }
    let d = &*d;
    guarded(user, 0, |st| display_cb(st, d))
}

fn display_cb(st: &mut State, d: &DispInfo) -> c_int {
    if std::env::var_os("RETINA_HWDEC_TRACE").is_some() {
        eprintln!("display ts={} idx={} known={:?}", d.timestamp, d.picture_index, st.tags.get(&d.timestamp));
    }
    let tag = match st.fifo.as_mut() {
        Some(q) => q.pop_front(),
        None => st.tags.remove(&d.timestamp),
    };
    let Some(tag) = tag else { return 1 };
    if st.only.as_ref().is_some_and(|o| !o.contains(&tag)) {
        return 1;
    }
    match display(st, d, tag) {
        Ok(()) => 1,
        Err(e) => {
            st.err = Some(e);
            0
        }
    }
}

fn display(st: &mut State, d: &DispInfo, tag: u64) -> Result<()> {
    let dev = st.dev;
    // SAFETY: ProcParams is plain data.
    let mut pp: ProcParams = unsafe { std::mem::zeroed() };
    pp.progressive = d.progressive;
    pp.top_field_first = d.top_field_first;
    pp.unpaired_field = (d.repeat_first_field < 0) as c_int;
    let (mut ptr, mut pitch) = (0u64, 0 as c_uint);
    dev.ck(unsafe { (dev.api.map)(st.decoder, d.picture_index, &mut ptr, &mut pitch, &mut pp) }, "cuvidMapVideoFrame")?;
    let (w, h) = (st.out_w, st.out_h);
    let pitch = pitch as usize;
    // The chroma plane follows the luma plane, whose height is rounded up to even.
    let luma_rows = (h + 1) & !1;
    let rows = luma_rows + h.div_ceil(2);
    let len = pitch * rows;
    let high = st.depth > 8;
    let res = (|| -> Result<()> {
        if st.host_len < len {
            if !st.host.is_null() {
                unsafe { (dev.api.cu_free_host)(st.host) };
                st.host = std::ptr::null_mut();
                st.host_len = 0;
            }
            dev.ck(unsafe { (dev.api.cu_alloc_host)(&mut st.host, len) }, "cuMemAllocHost")?;
            st.host_len = len;
        }
        let cp = Memcpy2D {
            src_x: 0,
            src_y: 0,
            src_type: MEMORYTYPE_DEVICE,
            src_host: std::ptr::null(),
            src_device: ptr,
            src_array: std::ptr::null_mut(),
            src_pitch: pitch,
            dst_x: 0,
            dst_y: 0,
            dst_type: MEMORYTYPE_HOST,
            dst_host: st.host,
            dst_device: 0,
            dst_array: std::ptr::null_mut(),
            dst_pitch: pitch,
            width: w << high as usize,
            height: rows,
        };
        let t = std::time::Instant::now();
        dev.ck(unsafe { (dev.api.cu_memcpy2d)(&cp) }, "cuMemcpy2D")?;
        COPY_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        COPY_BYTES.fetch_add(((w * rows) << high as usize) as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    })();
    unsafe { (dev.api.unmap)(st.decoder, ptr) };
    res?;
    // SAFETY: `len` bytes of pinned memory were just written.
    let src = unsafe { std::slice::from_raw_parts(st.host as *const u8, len) };
    let (w, h) = st.crop;
    if high && st.high_out {
        let (y, u, v) = (&mut st.y, &mut st.u, &mut st.v);
        super::p016_planes_to_hi(&src[..pitch * luma_rows], pitch, &src[pitch * luma_rows..], pitch, w, h, st.depth, &mut st.hi, [y, u, v]);
        if let Some(out) = st.out {
            let cw = w.div_ceil(2);
            let [hy, hu, hv] = &st.hi;
            let hi = crate::media::frame::Hi { y: hy, u: hu, v: hv, sy: w, suv: cw, depth: st.depth };
            // SAFETY: set by `feed` for the duration of the parse call this callback runs in.
            unsafe { (*out)(Picture { w, h, y: &st.y, u: &st.u, v: &st.v, sy: w, suv: cw, tag, hi: Some(hi) }) };
        }
        return Ok(());
    }
    let (mut y, mut u, mut v) = (std::mem::take(&mut st.y), std::mem::take(&mut st.u), std::mem::take(&mut st.v));
    super::nv12_to_i420(src, pitch, w, h, pitch * luma_rows, high, st.depth, &mut y, &mut u, &mut v);
    if let Some(out) = st.out {
        let cw = w.div_ceil(2);
        // SAFETY: set by `feed` for the duration of the parse call this callback runs in.
        unsafe { (*out)(Picture { w, h, y: &y, u: &u, v: &v, sy: w, suv: cw, tag, hi: None }) };
    }
    (st.y, st.u, st.v) = (y, u, v);
    Ok(())
}

/// Time spent copying pictures from video memory, and bytes copied (all decoders).
pub static COPY_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static COPY_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Sizes and offsets a C compiler gives for nv-codec-headers n13 on x86-64 Linux (and, for the
    /// structures holding `unsigned long`, the LLP64 layout of x86-64 Windows).
    #[test]
    fn layout() {
        assert_eq!(size_of::<VideoFormat>(), 64);
        assert_eq!(offset_of!(VideoFormat, min_surfaces), 15);
        assert_eq!(offset_of!(VideoFormat, coded_width), 16);
        assert_eq!(offset_of!(VideoFormat, left), 24);
        assert_eq!(offset_of!(VideoFormat, chroma_format), 40);
        assert_eq!(offset_of!(VideoFormat, signal), 56);
        #[cfg(not(windows))]
        {
            assert_eq!(size_of::<Packet>(), 32);
            assert_eq!(offset_of!(Packet, timestamp), 24);
        }
        // Windows (LLP64): `unsigned long` is 32 bits.
        #[cfg(windows)]
        {
            assert_eq!(size_of::<Packet>(), 24);
            assert_eq!(offset_of!(Packet, payload), 8);
            assert_eq!(offset_of!(Packet, timestamp), 16);
        }
        assert_eq!(size_of::<DispInfo>(), 24);
        assert_eq!(offset_of!(DispInfo, timestamp), 16);
        assert_eq!(size_of::<ParserParams>(), 136);
        assert_eq!(offset_of!(ParserParams, max_display_delay), 16);
        assert_eq!(offset_of!(ParserParams, user), 40);
        assert_eq!(offset_of!(ParserParams, on_sequence), 48);
        assert_eq!(offset_of!(ParserParams, on_sei), 80);
        assert_eq!(offset_of!(ParserParams, ext_info), 128);
        #[cfg(not(windows))]
        {
            assert_eq!(size_of::<CreateInfo>(), 176);
            assert_eq!(offset_of!(CreateInfo, codec), 24);
            assert_eq!(offset_of!(CreateInfo, creation_flags), 32);
            assert_eq!(offset_of!(CreateInfo, max_width), 56);
            assert_eq!(offset_of!(CreateInfo, display_area), 80);
            assert_eq!(offset_of!(CreateInfo, output_format), 88);
            assert_eq!(offset_of!(CreateInfo, target_width), 96);
            assert_eq!(offset_of!(CreateInfo, lock), 120);
            assert_eq!(offset_of!(CreateInfo, target_rect), 128);
            assert_eq!(offset_of!(CreateInfo, histogram), 136);
            assert_eq!(offset_of!(CreateInfo, reserved2), 152);
        }
        #[cfg(windows)]
        {
            assert_eq!(size_of::<CreateInfo>(), 112);
            assert_eq!(offset_of!(CreateInfo, codec), 12);
            assert_eq!(offset_of!(CreateInfo, creation_flags), 20);
            assert_eq!(offset_of!(CreateInfo, max_width), 32);
            assert_eq!(offset_of!(CreateInfo, display_area), 44);
            assert_eq!(offset_of!(CreateInfo, output_format), 52);
            assert_eq!(offset_of!(CreateInfo, target_width), 60);
            assert_eq!(offset_of!(CreateInfo, lock), 72);
            assert_eq!(offset_of!(CreateInfo, target_rect), 80);
            assert_eq!(offset_of!(CreateInfo, histogram), 88);
            assert_eq!(offset_of!(CreateInfo, reserved2), 96);
        }
        assert_eq!(size_of::<ProcParams>(), 264);
        assert_eq!(offset_of!(ProcParams, raw_input), 24);
        assert_eq!(offset_of!(ProcParams, stream), 56);
        assert_eq!(offset_of!(ProcParams, reserved), 64);
        assert_eq!(offset_of!(ProcParams, histogram), 248);
        assert_eq!(offset_of!(ProcParams, ext), 256);
        assert_eq!(size_of::<Caps>(), 88);
        assert_eq!(offset_of!(Caps, supported), 24);
        assert_eq!(offset_of!(Caps, max_width), 28);
        assert_eq!(offset_of!(Caps, min_width), 40);
        assert_eq!(size_of::<Memcpy2D>(), 128);
        assert_eq!(offset_of!(Memcpy2D, src_type), 16);
        assert_eq!(offset_of!(Memcpy2D, src_host), 24);
        assert_eq!(offset_of!(Memcpy2D, src_device), 32);
        assert_eq!(offset_of!(Memcpy2D, src_pitch), 48);
        assert_eq!(offset_of!(Memcpy2D, dst_x), 56);
        assert_eq!(offset_of!(Memcpy2D, dst_type), 72);
        assert_eq!(offset_of!(Memcpy2D, dst_host), 80);
        assert_eq!(offset_of!(Memcpy2D, dst_device), 88);
        assert_eq!(offset_of!(Memcpy2D, dst_array), 96);
        assert_eq!(offset_of!(Memcpy2D, dst_pitch), 104);
        assert_eq!(offset_of!(Memcpy2D, width), 112);
        assert_eq!(offset_of!(Memcpy2D, height), 120);
    }
}
