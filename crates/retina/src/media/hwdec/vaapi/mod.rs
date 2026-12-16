//! VA-API (`libva.so.2`, `libva-drm.so.2`, MIT), opened at run time. The declarations follow
//! libva 1.23's headers; `tests::layout` pins the sizes and offsets a C compiler gives for them.
//!
//! VA-API decodes "stateless": the application parses the bitstream and hands the driver the
//! picture parameters. VP9 uses `rusty_vp9`'s uncompressed-header parser; H.264,
//! HEVC and AV1 each have their own parameter builders. Pictures are
//! scaled with the video processor (VPP) on request, then copied out with `vaGetImage`.

mod av1;
mod cros;
mod h264;
mod hevc;
pub(super) mod va_sys;

use super::super::codec::{Codec, Decoder, StreamInfo};
use super::super::h264::Picture;
use super::dl::Lib;
use anyhow::{anyhow, bail, Result};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::sync::OnceLock;

type VADisplay = *mut c_void;
type VAStatus = c_int;
type VaId = c_uint;
pub(super) const INVALID: VaId = 0xffff_ffff;

pub(super) const PROFILE_VP9_0: c_int = 19;
pub(super) const PROFILE_NONE: c_int = -1;
pub(super) const PROFILE_HEVC_MAIN: c_int = 17;
pub(super) const PROFILE_HEVC_MAIN10: c_int = 18;
pub(super) const PROFILE_AV1_0: c_int = 32;
pub(super) const ENTRY_VLD: c_int = 1;
pub(super) const ENTRY_VIDEO_PROC: c_int = 10;
pub(super) const RT_FORMAT_YUV420: c_uint = 1;
pub(super) const FOURCC_NV12: u32 = 0x3231_564E;
pub(super) const PROGRESSIVE: c_int = 1;
pub(super) const BUF_PICTURE: c_int = 0;
pub(super) const BUF_IQ_MATRIX: c_int = 1;
pub(super) const RT_FORMAT_YUV420_10: c_uint = 0x100;
pub(super) const FOURCC_P010: u32 = 0x3031_3050;
pub(super) const BUF_SLICE_PARAM: c_int = 4;
pub(super) const BUF_SLICE_DATA: c_int = 5;
pub(super) const BUF_PROC_PIPELINE: c_int = 41;
pub(super) const FILTER_SCALING_HQ: u32 = 0x200;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PicVp9 {
    frame_width: u16,
    frame_height: u16,
    reference_frames: [VaId; 8],
    pic_fields: u32,
    filter_level: u8,
    sharpness_level: u8,
    log2_tile_rows: u8,
    log2_tile_columns: u8,
    frame_header_length_in_bytes: u8,
    first_partition_size: u16,
    mb_segment_tree_probs: [u8; 7],
    segment_pred_probs: [u8; 3],
    profile: u8,
    bit_depth: u8,
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct SegVp9 {
    segment_flags: u16,
    filter_level: [[u8; 2]; 4],
    luma_ac_quant_scale: i16,
    luma_dc_quant_scale: i16,
    chroma_ac_quant_scale: i16,
    chroma_dc_quant_scale: i16,
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct SliceVp9 {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    seg_param: [SegVp9; 8],
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Image {
    image_id: VaId,
    format: [u32; 12],
    buf: VaId,
    width: u16,
    height: u16,
    data_size: u32,
    num_planes: u32,
    pitches: [u32; 3],
    offsets: [u32; 3],
    num_palette_entries: i32,
    entry_bytes: i32,
    component_order: [i8; 4],
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Rect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

/// `VAProcPipelineParameterBuffer` up to the fields used; the rest stays zero.
#[repr(C)]
pub(crate) struct Pipeline {
    surface: VaId,
    surface_region: *const Rect,
    surface_color_standard: c_uint,
    output_region: *const Rect,
    output_background_color: u32,
    output_color_standard: c_uint,
    pipeline_flags: u32,
    filter_flags: u32,
    rest: [u8; 224 - 48],
}

struct Api {
    _va: Lib,
    _drm: Lib,
    get_display_drm: unsafe extern "C" fn(c_int) -> VADisplay,
    initialize: unsafe extern "C" fn(VADisplay, *mut c_int, *mut c_int) -> VAStatus,
    set_error_cb: unsafe extern "C" fn(VADisplay, *mut c_void, *mut c_void) -> *mut c_void,
    set_info_cb: unsafe extern "C" fn(VADisplay, *mut c_void, *mut c_void) -> *mut c_void,
    vendor: unsafe extern "C" fn(VADisplay) -> *const c_char,
    error_str: unsafe extern "C" fn(VAStatus) -> *const c_char,
    max_entrypoints: unsafe extern "C" fn(VADisplay) -> c_int,
    query_entrypoints: unsafe extern "C" fn(VADisplay, c_int, *mut c_int, *mut c_int) -> VAStatus,
    create_config: unsafe extern "C" fn(VADisplay, c_int, c_int, *mut c_void, c_int, *mut VaId) -> VAStatus,
    destroy_config: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
    create_surfaces: unsafe extern "C" fn(VADisplay, c_uint, c_uint, c_uint, *mut VaId, c_uint, *mut c_void, c_uint) -> VAStatus,
    destroy_surfaces: unsafe extern "C" fn(VADisplay, *mut VaId, c_int) -> VAStatus,
    create_context: unsafe extern "C" fn(VADisplay, VaId, c_int, c_int, c_int, *mut VaId, c_int, *mut VaId) -> VAStatus,
    destroy_context: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
    create_buffer: unsafe extern "C" fn(VADisplay, VaId, c_int, c_uint, c_uint, *mut c_void, *mut VaId) -> VAStatus,
    destroy_buffer: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
    begin: unsafe extern "C" fn(VADisplay, VaId, VaId) -> VAStatus,
    render: unsafe extern "C" fn(VADisplay, VaId, *mut VaId, c_int) -> VAStatus,
    end: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
    sync: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
    create_image: unsafe extern "C" fn(VADisplay, *mut [u32; 12], c_int, c_int, *mut Image) -> VAStatus,
    derive_image: unsafe extern "C" fn(VADisplay, VaId, *mut Image) -> VAStatus,
    get_image: unsafe extern "C" fn(VADisplay, VaId, c_int, c_int, c_uint, c_uint, VaId) -> VAStatus,
    destroy_image: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
    map: unsafe extern "C" fn(VADisplay, VaId, *mut *mut c_void) -> VAStatus,
    unmap: unsafe extern "C" fn(VADisplay, VaId) -> VAStatus,
}

pub(super) struct Display {
    api: Api,
    dpy: VADisplay,
    vendor: String,
    node: String,
    entry: Vec<(c_int, Vec<c_int>)>,
}

// SAFETY: libva displays may be used from several threads (the driver locks).
unsafe impl Send for Display {}
unsafe impl Sync for Display {}

static DISPLAY: OnceLock<Result<Display, String>> = OnceLock::new();

/// The VA display (one per process: the render node the first decoder asked for).
fn display(node: Option<&str>) -> Result<&'static Display> {
    DISPLAY.get_or_init(|| load(node).map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

fn load(node: Option<&str>) -> Result<Display> {
    let va = Lib::open(&["libva.so.2", "libva.so"])?;
    let drm = Lib::open(&["libva-drm.so.2", "libva-drm.so"])?;
    // SAFETY: the types are the C prototypes of these libva entry points.
    let api = unsafe {
        Api {
            get_display_drm: drm.sym("vaGetDisplayDRM")?,
            initialize: va.sym("vaInitialize")?,
            set_error_cb: va.sym("vaSetErrorCallback")?,
            set_info_cb: va.sym("vaSetInfoCallback")?,
            vendor: va.sym("vaQueryVendorString")?,
            error_str: va.sym("vaErrorStr")?,
            max_entrypoints: va.sym("vaMaxNumEntrypoints")?,
            query_entrypoints: va.sym("vaQueryConfigEntrypoints")?,
            create_config: va.sym("vaCreateConfig")?,
            destroy_config: va.sym("vaDestroyConfig")?,
            create_surfaces: va.sym("vaCreateSurfaces")?,
            destroy_surfaces: va.sym("vaDestroySurfaces")?,
            create_context: va.sym("vaCreateContext")?,
            destroy_context: va.sym("vaDestroyContext")?,
            create_buffer: va.sym("vaCreateBuffer")?,
            destroy_buffer: va.sym("vaDestroyBuffer")?,
            begin: va.sym("vaBeginPicture")?,
            render: va.sym("vaRenderPicture")?,
            end: va.sym("vaEndPicture")?,
            sync: va.sym("vaSyncSurface")?,
            create_image: va.sym("vaCreateImage")?,
            derive_image: va.sym("vaDeriveImage")?,
            get_image: va.sym("vaGetImage")?,
            destroy_image: va.sym("vaDestroyImage")?,
            map: va.sym("vaMapBuffer")?,
            unmap: va.sym("vaUnmapBuffer")?,
            _va: va,
            _drm: drm,
        }
    };
    let nodes: Vec<String> = match node {
        Some(n) => vec![n.to_string()],
        // Not the NVIDIA GPU's node: a VA driver there (nvidia-vaapi-driver) runs on CUDA, which
        // NVDEC's video memory check (NVML) is there to keep off a full GPU.
        None => (128..136)
            .map(|i| format!("/dev/dri/renderD{i}"))
            .filter(|p| std::path::Path::new(p).exists())
            .filter(|p| {
                let name = p.rsplit('/').next().unwrap_or("");
                std::fs::read_link(format!("/sys/class/drm/{name}/device/driver")).map(|d| !d.ends_with("nvidia")).unwrap_or(true)
            })
            .collect(),
    };
    let mut errs = vec![];
    for node in nodes {
        let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&node) else {
            errs.push(format!("{node}: cannot open"));
            continue;
        };
        use std::os::fd::IntoRawFd;
        let fd = f.into_raw_fd();
        // SAFETY: libva calls on a display made from an open DRM fd.
        unsafe {
            let dpy = (api.get_display_drm)(fd);
            if dpy.is_null() {
                libc::close(fd);
                errs.push(format!("{node}: no VA display"));
                continue;
            }
            // libva prints its info and errors on stderr unless told otherwise.
            if std::env::var_os("RETINA_HWDEC_LOG").is_none() {
                (api.set_error_cb)(dpy, std::ptr::null_mut(), std::ptr::null_mut());
                (api.set_info_cb)(dpy, std::ptr::null_mut(), std::ptr::null_mut());
            }
            let (mut major, mut minor) = (0, 0);
            let r = (api.initialize)(dpy, &mut major, &mut minor);
            if r != 0 {
                errs.push(format!("{node}: vaInitialize: {}", CStr::from_ptr((api.error_str)(r)).to_string_lossy()));
                continue;
            }
            let vendor = CStr::from_ptr((api.vendor)(dpy)).to_string_lossy().into_owned();
            let max = (api.max_entrypoints)(dpy).max(1) as usize;
            let mut entry = vec![];
            for p in [PROFILE_VP9_0, PROFILE_NONE, 6, 7, 13, PROFILE_HEVC_MAIN, PROFILE_HEVC_MAIN10, PROFILE_AV1_0] {
                let mut list = vec![0 as c_int; max];
                let mut n = 0;
                if (api.query_entrypoints)(dpy, p, list.as_mut_ptr(), &mut n) == 0 {
                    list.truncate(n.max(0) as usize);
                    entry.push((p, list));
                }
            }
            return Ok(Display { api, dpy, vendor, node, entry });
        }
    }
    bail!("no VA-API device: {}", errs.join("; "))
}

impl Display {
    fn ck(&self, r: VAStatus, what: &str) -> Result<()> {
        if r != 0 {
            // SAFETY: vaErrorStr returns a static string.
            let s = unsafe { CStr::from_ptr((self.api.error_str)(r)) }.to_string_lossy().into_owned();
            bail!("{what}: {s}");
        }
        Ok(())
    }
    fn has(&self, profile: c_int, entry: c_int) -> bool {
        self.entry.iter().any(|(p, l)| *p == profile && l.contains(&entry))
    }
}

/// The VA profile and surface format for this stream, if this code can decode it.
pub(super) fn profile_of(codec: Codec, info: &StreamInfo) -> Result<(c_int, c_uint)> {
    let what = || format!("{} {}", codec.name(), info.pix_fmt());
    if info.chroma != 1 {
        bail!("{} is not wired up for VA-API (4:2:0 only)", what());
    }
    let rt = if info.bit_depth > 8 { RT_FORMAT_YUV420_10 } else { RT_FORMAT_YUV420 };
    Ok(match codec {
        Codec::Vp9 if info.bit_depth == 8 => (PROFILE_VP9_0, rt),
        Codec::H264 => (h264::profile(info).ok_or_else(|| anyhow!("{} is not wired up for VA-API", what()))?, rt),
        Codec::Hevc if info.bit_depth <= 10 => (if info.bit_depth > 8 { PROFILE_HEVC_MAIN10 } else { PROFILE_HEVC_MAIN }, rt),
        Codec::Av1 if info.bit_depth <= 10 => (PROFILE_AV1_0, rt),
        _ => bail!("{} is not wired up for VA-API", what()),
    })
}

pub fn supports(codec: Codec, info: &StreamInfo, node: Option<&str>) -> Result<()> {
    let (profile, _) = profile_of(codec, info)?;
    let d = display(node)?;
    if !d.has(profile, ENTRY_VLD) {
        bail!("{} ({}) cannot decode {} {}", d.vendor, d.node, codec.name(), info.pix_fmt());
    }
    Ok(())
}

/// Time spent copying pictures out of video memory (all decoders), and waiting for the
/// decoder (and the scaler) to finish them.
pub static COPY_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SYNC_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The VP9 state that carries from frame to frame (and is reset by key and intra-only frames).
#[derive(Clone)]
struct Carry {
    lf_ref: [i32; 4],
    lf_mode: [i32; 2],
    seg_enabled: [[bool; 4]; 8],
    seg_data: [[i32; 4]; 8],
    seg_abs: bool,
}

impl Default for Carry {
    fn default() -> Carry {
        Carry { lf_ref: [1, 0, -1, -1], lf_mode: [0, 0], seg_enabled: [[false; 4]; 8], seg_data: [[0; 4]; 8], seg_abs: false }
    }
}

struct Vpp {
    config: VaId,
    ctx: VaId,
    surface: VaId,
}

/// A VA-API decoder for this stream.
pub fn open(codec: Codec, info: &StreamInfo, config: &[u8], node: Option<&str>, out: Option<(u32, u32)>) -> Result<Box<dyn Decoder>> {
    supports(codec, info, node)?;
    Ok(match codec {
        Codec::Vp9 => Box::new(Vp9::new(info, node, out)?),
        Codec::H264 => Box::new(h264::H264::new(info, config, node, out)?),
        Codec::Hevc => Box::new(hevc::Hevc::new(info, config, node, out)?),
        Codec::Av1 => Box::new(av1::Av1::new(info, config, node, out)?),
        Codec::Vp8 => bail!("VP8 is not wired up for VA-API"),
        Codec::Ffv1 => bail!("FFV1 has no VA-API decoder"),
    })
}

/// The bytes of a plain-data parameter structure.
pub(super) fn bytes_of<T>(v: &T) -> &[u8] {
    // SAFETY: the parameter structures are plain C data without padding requirements on read.
    unsafe { std::slice::from_raw_parts(v as *const T as *const u8, std::mem::size_of::<T>()) }
}

/// What every VA-API decoder holds: the decode context and its surfaces, the scaler, the image
/// pictures are read through.
pub(super) struct Session {
    pub d: &'static Display,
    config: VaId,
    pub ctx: VaId,
    pub surfaces: Vec<VaId>,
    pub w: u32,
    pub h: u32,
    /// The size handed out (the coded size cropped to the picture).
    pub crop: (u32, u32),
    /// 10-bit surfaces (read back as P010).
    ten: bool,
    rt: c_uint,
    out: Option<(u32, u32)>,
    vpp: Option<Vpp>,
    image: Option<Image>,
    pub only: Option<std::collections::HashSet<u64>>,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    /// 10-bit pictures go out as their samples ([`Picture::hi`]), in these planes.
    pub high_out: bool,
    hi: [Vec<u16>; 3],
}

impl Session {
    /// A decode context for `profile` with `n` surfaces of `w × h` (even-rounded).
    pub fn new(profile: c_int, rt_format: c_uint, w: u32, h: u32, n: usize, node: Option<&str>, out: Option<(u32, u32)>) -> Result<Session> {
        let d = display(node)?;
        let mut s = Session {
            d,
            config: INVALID,
            ctx: INVALID,
            surfaces: vec![INVALID; n],
            w,
            h,
            crop: (w, h),
            ten: rt_format == RT_FORMAT_YUV420_10,
            rt: rt_format,
            out,
            vpp: None,
            image: None,
            only: None,
            y: vec![],
            u: vec![],
            v: vec![],
            high_out: false,
            hi: Default::default(),
        };
        let api = &d.api;
        // SAFETY: libva calls with valid out pointers; what they create is destroyed in Drop.
        unsafe {
            d.ck((api.create_config)(d.dpy, profile, ENTRY_VLD, std::ptr::null_mut(), 0, &mut s.config), "vaCreateConfig")?;
            let n = s.surfaces.len() as c_uint;
            d.ck((api.create_surfaces)(d.dpy, rt_format, (w + 1) & !1, (h + 1) & !1, s.surfaces.as_mut_ptr(), n, std::ptr::null_mut(), 0), "vaCreateSurfaces")?;
            d.ck(
                (api.create_context)(d.dpy, s.config, w as c_int, h as c_int, PROGRESSIVE, s.surfaces.as_mut_ptr(), n as c_int, &mut s.ctx),
                "vaCreateContext",
            )?;
            if let Some((ow, oh)) = out {
                if !d.has(PROFILE_NONE, ENTRY_VIDEO_PROC) {
                    bail!("{} has no video processor to scale with", d.vendor);
                }
                let mut v = Vpp { config: INVALID, ctx: INVALID, surface: INVALID };
                d.ck((api.create_config)(d.dpy, PROFILE_NONE, ENTRY_VIDEO_PROC, std::ptr::null_mut(), 0, &mut v.config), "vaCreateConfig (VPP)")?;
                d.ck((api.create_surfaces)(d.dpy, RT_FORMAT_YUV420, ow, oh, &mut v.surface, 1, std::ptr::null_mut(), 0), "vaCreateSurfaces (VPP)")?;
                d.ck((api.create_context)(d.dpy, v.config, ow as c_int, oh as c_int, PROGRESSIVE, &mut v.surface, 1, &mut v.ctx), "vaCreateContext (VPP)")?;
                s.vpp = Some(v);
            }
        }
        Ok(s)
    }

    /// Make the decode context `w × h` (the coded size of the sequence: radeonsi decodes to
    /// the context's size), with new surfaces. Every reference is lost.
    pub fn reshape(&mut self, w: u32, h: u32) -> Result<()> {
        if (w, h) == (self.w, self.h) {
            return Ok(());
        }
        let d = self.d;
        let api = &d.api;
        let n = self.surfaces.len();
        // SAFETY: the context and surfaces this session made, replaced by new ones.
        unsafe {
            if self.ctx != INVALID {
                (api.destroy_context)(d.dpy, self.ctx);
                self.ctx = INVALID;
            }
            if self.surfaces[0] != INVALID {
                (api.destroy_surfaces)(d.dpy, self.surfaces.as_mut_ptr(), n as c_int);
                self.surfaces = vec![INVALID; n];
            }
            d.ck(
                (api.create_surfaces)(d.dpy, self.rt, (w + 1) & !1, (h + 1) & !1, self.surfaces.as_mut_ptr(), n as c_uint, std::ptr::null_mut(), 0),
                "vaCreateSurfaces",
            )?;
            d.ck(
                (api.create_context)(d.dpy, self.config, w as c_int, h as c_int, PROGRESSIVE, self.surfaces.as_mut_ptr(), n as c_int, &mut self.ctx),
                "vaCreateContext",
            )?;
        }
        (self.w, self.h) = (w, h);
        Ok(())
    }

    pub fn with_crop(mut self, w: u32, h: u32) -> Session {
        self.crop = (w, h);
        self
    }

    /// Decode one picture into `target` from these parameter and data buffers.
    pub fn render(&self, target: VaId, bufs: &[(c_int, &[u8])]) -> Result<()> {
        let arrays: Vec<(c_int, usize, usize, &[u8])> = bufs.iter().map(|(t, d)| (*t, d.len(), 1, *d)).collect();
        self.render_arrays(target, &arrays)
    }

    /// [`Session::render`] with buffers of `count` elements of `size` bytes (AV1's per-tile
    /// slice parameters go in one buffer).
    pub fn render_arrays(&self, target: VaId, bufs: &[(c_int, usize, usize, &[u8])]) -> Result<()> {
        let d = self.d;
        let api = &d.api;
        let mut ids = vec![];
        let r = (|| -> Result<()> {
            for (ty, size, count, data) in bufs {
                debug_assert_eq!(size * count, data.len());
                let mut id = INVALID;
                // SAFETY: `data` holds size * count bytes; libva copies them.
                d.ck(
                    unsafe { (api.create_buffer)(d.dpy, self.ctx, *ty, *size as c_uint, *count as c_uint, data.as_ptr() as *mut c_void, &mut id) },
                    "vaCreateBuffer",
                )?;
                ids.push(id);
            }
            // SAFETY: libva calls on this decoder's context and buffers.
            unsafe {
                d.ck((api.begin)(d.dpy, self.ctx, target), "vaBeginPicture")?;
                d.ck((api.render)(d.dpy, self.ctx, ids.as_mut_ptr(), ids.len() as c_int), "vaRenderPicture")?;
                d.ck((api.end)(d.dpy, self.ctx), "vaEndPicture")
            }
        })();
        for id in ids {
            // SAFETY: buffers created above.
            unsafe { (api.destroy_buffer)(d.dpy, id) };
        }
        r
    }

    /// Copy a decoded surface out (through the video processor when scaling) and hand it over.
    pub fn emit(&mut self, surface: VaId, w: u32, h: u32, tag: u64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        if self.only.as_ref().is_some_and(|o| !o.contains(&tag)) {
            return Ok(());
        }
        let d = self.d;
        let api = &d.api;
        let t = std::time::Instant::now();
        let (mut src, mut ow, mut oh) = (surface, w, h);
        // SAFETY: libva calls on surfaces and images this decoder owns.
        unsafe {
            if let (Some(v), Some((tw, th))) = (&self.vpp, self.out) {
                let inr = Rect { x: 0, y: 0, width: w as u16, height: h as u16 };
                let outr = Rect { x: 0, y: 0, width: tw as u16, height: th as u16 };
                let pp = Pipeline {
                    surface,
                    surface_region: &inr,
                    surface_color_standard: 0,
                    output_region: &outr,
                    output_background_color: 0xff00_0000,
                    output_color_standard: 0,
                    pipeline_flags: 0,
                    filter_flags: FILTER_SCALING_HQ,
                    rest: [0; 224 - 48],
                };
                let mut id = INVALID;
                d.ck(
                    (api.create_buffer)(d.dpy, v.ctx, BUF_PROC_PIPELINE, std::mem::size_of::<Pipeline>() as c_uint, 1, &pp as *const _ as *mut c_void, &mut id),
                    "vaCreateBuffer (VPP)",
                )?;
                let r = (|| -> Result<()> {
                    d.ck((api.begin)(d.dpy, v.ctx, v.surface), "vaBeginPicture (VPP)")?;
                    d.ck((api.render)(d.dpy, v.ctx, &mut id, 1), "vaRenderPicture (VPP)")?;
                    d.ck((api.end)(d.dpy, v.ctx), "vaEndPicture (VPP)")
                })();
                (api.destroy_buffer)(d.dpy, id);
                r?;
                (src, ow, oh) = (v.surface, tw, th);
            }
            d.ck((api.sync)(d.dpy, src), "vaSyncSurface")?;
            SYNC_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            let t = std::time::Instant::now();
            // Map the surface itself (one copy less) unless the driver cannot.
            let mut derive = std::env::var_os("RETINA_HWDEC_GETIMAGE").is_none();
            // The scaler writes 8-bit surfaces; decoded 10-bit ones are read as P010.
            let want = if self.ten && src == surface { FOURCC_P010 } else { FOURCC_NV12 };
            if self.image.is_some_and(|i| i.format[0] != want) {
                (api.destroy_image)(d.dpy, self.image.take().unwrap().image_id);
            }
            let (iw, ih) = ((ow + 1) & !1, (oh + 1) & !1);
            if self.image.is_some_and(|i| (i.width as u32, i.height as u32) != (iw, ih)) {
                (api.destroy_image)(d.dpy, self.image.take().unwrap().image_id);
            }
            let mut derived: Image = std::mem::zeroed();
            if derive && ((api.derive_image)(d.dpy, src, &mut derived) != 0 || derived.format[0] != want) {
                if derived.image_id != 0 && derived.format[0] != want {
                    (api.destroy_image)(d.dpy, derived.image_id);
                }
                derive = false;
            }
            if !derive && self.image.is_none() {
                let mut fmt = [0u32; 12];
                fmt[0] = want;
                fmt[1] = 1; // VA_LSB_FIRST
                fmt[2] = if want == FOURCC_P010 { 24 } else { 12 };
                let mut img: Image = std::mem::zeroed();
                d.ck((api.create_image)(d.dpy, &mut fmt, iw as c_int, ih as c_int, &mut img), "vaCreateImage")?;
                self.image = Some(img);
            }
            let img = if derive { derived } else { self.image.unwrap() };
            if !derive {
                d.ck((api.get_image)(d.dpy, src, 0, 0, iw, ih, img.image_id), "vaGetImage")?;
            }
            let mut p: *mut c_void = std::ptr::null_mut();
            d.ck((api.map)(d.dpy, img.buf, &mut p), "vaMapBuffer")?;
            let data = std::slice::from_raw_parts(p as *const u8, img.data_size as usize);
            let (pitch, uv) = (img.pitches[0] as usize, img.offsets[1] as usize);
            let (mut y, mut u, mut v) = (std::mem::take(&mut self.y), std::mem::take(&mut self.u), std::mem::take(&mut self.v));
            let high = want == FOURCC_P010;
            if img.pitches[1] as usize == pitch {
                if high && self.high_out {
                    super::p016_planes_to_hi(&data[..uv], pitch, &data[uv..], pitch, ow as usize, oh as usize, 10, &mut self.hi, [&mut y, &mut u, &mut v]);
                } else {
                    super::nv12_to_i420(data, pitch, ow as usize, oh as usize, uv, high, if high { 10 } else { 8 }, &mut y, &mut u, &mut v);
                }
            }
            (api.unmap)(d.dpy, img.buf);
            if derive {
                (api.destroy_image)(d.dpy, img.image_id);
            }
            COPY_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            if img.pitches[1] as usize != pitch {
                bail!("NV12 image with different luma and chroma pitches");
            }
            let (w, h) = (ow as usize, oh as usize);
            if high && self.high_out {
                let [hy, hu, hv] = &self.hi;
                let hi = crate::media::frame::Hi { y: hy, u: hu, v: hv, sy: w, suv: w.div_ceil(2), depth: 10 };
                out(Picture { w, h, y: &y, u: &u, v: &v, sy: w, suv: w.div_ceil(2), tag, hi: Some(hi) });
            } else {
                out(Picture { w, h, y: &y, u: &u, v: &v, sy: w, suv: w.div_ceil(2), tag, hi: None });
            }
            (self.y, self.u, self.v) = (y, u, v);
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let d = self.d;
        let api = &d.api;
        // SAFETY: objects this session created, destroyed once.
        unsafe {
            if let Some(img) = self.image.take() {
                (api.destroy_image)(d.dpy, img.image_id);
            }
            if let Some(mut v) = self.vpp.take() {
                (api.destroy_context)(d.dpy, v.ctx);
                (api.destroy_surfaces)(d.dpy, &mut v.surface, 1);
                (api.destroy_config)(d.dpy, v.config);
            }
            if self.ctx != INVALID {
                (api.destroy_context)(d.dpy, self.ctx);
            }
            if self.surfaces[0] != INVALID {
                (api.destroy_surfaces)(d.dpy, self.surfaces.as_mut_ptr(), self.surfaces.len() as c_int);
            }
            if self.config != INVALID {
                (api.destroy_config)(d.dpy, self.config);
            }
        }
    }
}

/// VP9 profile 0.
pub struct Vp9 {
    s: Session,
    /// Surface index held by each of the 8 reference slots.
    slots: [Option<usize>; 8],
    dims: [(u32, u32); 8],
    carry: Carry,
}

impl Vp9 {
    fn new(info: &StreamInfo, node: Option<&str>, out: Option<(u32, u32)>) -> Result<Vp9> {
        Ok(Vp9 {
            s: Session::new(PROFILE_VP9_0, RT_FORMAT_YUV420, info.width, info.height, 10, node, out)?,
            slots: [None; 8],
            dims: [(0, 0); 8],
            carry: Carry::default(),
        })
    }

    fn frame(&mut self, f: &[u8], tag: u64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let mut r = rusty_vp9::BitReader::new(f);
        let hd = rusty_vp9::parse_uncompressed_header(&mut r, &self.dims).map_err(|e| anyhow!("VP9 header: {e:?}"))?;
        if hd.show_existing_frame {
            let s = self.slots[hd.frame_to_show as usize].ok_or_else(|| anyhow!("VP9: shows an empty slot"))?;
            let (w, h) = self.dims[hd.frame_to_show as usize];
            return self.s.emit(self.s.surfaces[s], w, h, tag, out);
        }
        if !hd.sized {
            return Ok(());
        }
        if hd.width > self.s.w || hd.height > self.s.h {
            bail!("VP9 frame of {}x{} in a stream of {}x{}: resizing streams are not wired up", hd.width, hd.height, self.s.w, self.s.h);
        }
        let reset = hd.key_frame || hd.intra_only || hd.error_resilient;
        if reset {
            self.carry = Carry::default();
        }
        for i in 0..4 {
            if hd.lf_ref_delta_updated[i] {
                self.carry.lf_ref[i] = hd.lf_ref_deltas[i];
            }
        }
        for i in 0..2 {
            if hd.lf_mode_delta_updated[i] {
                self.carry.lf_mode[i] = hd.lf_mode_deltas[i];
            }
        }
        if hd.seg_enabled && hd.seg_update_data {
            self.carry.seg_enabled = hd.seg_feature_enabled;
            self.carry.seg_data = hd.seg_feature_data;
            self.carry.seg_abs = hd.seg_abs_delta;
        }
        // A surface no slot holds.
        let cur = (0..self.s.surfaces.len()).find(|i| !self.slots.contains(&Some(*i))).ok_or_else(|| anyhow!("VP9: no free surface"))?;
        let refresh = if hd.key_frame { 0xff } else { hd.refresh_frame_flags };
        let mut p = PicVp9 {
            frame_width: hd.width as u16,
            frame_height: hd.height as u16,
            reference_frames: [INVALID; 8],
            filter_level: hd.loop_filter_level as u8,
            sharpness_level: hd.loop_filter_sharpness as u8,
            log2_tile_rows: hd.tile_rows_log2 as u8,
            log2_tile_columns: hd.tile_cols_log2 as u8,
            frame_header_length_in_bytes: hd.uncompressed_bytes as u8,
            first_partition_size: hd.header_size as u16,
            mb_segment_tree_probs: hd.seg_tree_probs,
            segment_pred_probs: hd.seg_pred_probs,
            profile: 0,
            bit_depth: 8,
            ..Default::default()
        };
        for i in 0..8 {
            if let Some(s) = self.slots[i] {
                p.reference_frames[i] = self.s.surfaces[s];
            }
        }
        let b = |v: bool| v as u32;
        p.pic_fields = 1 // subsampling_x
            | 1 << 1 // subsampling_y
            | b(!hd.key_frame) << 2
            | b(hd.show_frame) << 3
            | b(hd.error_resilient) << 4
            | b(hd.intra_only) << 5
            | b(hd.allow_high_precision_mv) << 6
            | (hd.interp_filter & 7) << 7
            | b(hd.frame_parallel_decoding_mode) << 10
            | (hd.reset_frame_context & 3) << 11
            | b(hd.refresh_frame_context) << 13
            | (hd.frame_context_idx & 3) << 14
            | b(hd.seg_enabled) << 16
            | b(hd.seg_temporal_update) << 17
            | b(hd.seg_update_map) << 18
            | (hd.ref_frame_idx[0] as u32 & 7) << 19
            | b(hd.ref_sign_bias[0]) << 22
            | (hd.ref_frame_idx[1] as u32 & 7) << 23
            | b(hd.ref_sign_bias[1]) << 26
            | (hd.ref_frame_idx[2] as u32 & 7) << 27
            | b(hd.ref_sign_bias[2]) << 30
            | b(hd.lossless) << 31;
        let mut sl = SliceVp9 { slice_data_size: f.len() as u32, ..Default::default() };
        let segs = if hd.seg_enabled { 8 } else { 1 };
        let c = &self.carry;
        for (i, sp) in sl.seg_param.iter_mut().enumerate().take(segs) {
            let feat = |j: usize| hd.seg_enabled && c.seg_enabled[i][j];
            let qindex =
                if feat(0) { (if c.seg_abs { c.seg_data[i][0] } else { hd.base_q_idx as i32 + c.seg_data[i][0] }).clamp(0, 255) } else { hd.base_q_idx as i32 };
            let q = |delta: i32, t: &[i16; 256]| t[(qindex + delta).clamp(0, 255) as usize];
            sp.luma_dc_quant_scale = q(hd.delta_q_y_dc, &DC_Q);
            sp.luma_ac_quant_scale = q(0, &AC_Q);
            sp.chroma_dc_quant_scale = q(hd.delta_q_uv_dc, &DC_Q);
            sp.chroma_ac_quant_scale = q(hd.delta_q_uv_ac, &AC_Q);
            let mut lvl = hd.loop_filter_level as i32;
            if feat(1) {
                lvl = (if c.seg_abs { c.seg_data[i][1] } else { lvl + c.seg_data[i][1] }).clamp(0, 63);
            }
            if !hd.lf_delta_enabled {
                sp.filter_level = [[lvl as u8; 2]; 4];
            } else {
                let shift = lvl >> 5;
                let intra = (lvl + (c.lf_ref[0] << shift)).clamp(0, 63) as u8;
                sp.filter_level[0] = [intra, intra];
                for rf in 1..4 {
                    for m in 0..2 {
                        sp.filter_level[rf][m] = (lvl + (c.lf_ref[rf] << shift) + (c.lf_mode[m] << shift)).clamp(0, 63) as u8;
                    }
                }
            }
            // reference_enabled, reference (2 bits), reference_skipped.
            sp.segment_flags = if feat(2) { 1 | ((c.seg_data[i][2] as u16 & 3) << 1) } else { 0 } | if feat(3) { 8 } else { 0 };
        }
        let target = self.s.surfaces[cur];
        self.s.render(target, &[(BUF_PICTURE, bytes_of(&p)), (BUF_SLICE_PARAM, bytes_of(&sl)), (BUF_SLICE_DATA, f)])?;
        for i in 0..8 {
            if refresh & (1 << i) != 0 {
                self.slots[i] = Some(cur);
                self.dims[i] = (hd.width, hd.height);
            }
        }
        if hd.show_frame {
            self.s.emit(target, hd.width, hd.height, tag, out)?;
        }
        Ok(())
    }
}

impl Decoder for Vp9 {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, _first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        for f in super::vp9_frames(sample) {
            self.frame(f, tag, out)?;
        }
        Ok(())
    }
    fn flush(&mut self, _out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        Ok(())
    }
    fn only(&mut self, tags: Option<std::collections::HashSet<u64>>) {
        self.s.only = tags;
    }
    fn high(&mut self, on: bool) {
        self.s.high_out = on;
    }
}

// VP9 8-bit quantizer lookup tables (dc_qlookup / ac_qlookup, VP9 bitstream specification),
// as transcribed in rusty_vp9 (Apache-2.0).
const DC_Q: [i16; 256] = [
    4, 8, 8, 9, 10, 11, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 23, 24, 25, 26, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 35, 36, 37, 38, 38, 39, 40,
    41, 42, 43, 43, 44, 45, 46, 47, 48, 48, 49, 50, 51, 52, 53, 53, 54, 55, 56, 57, 57, 58, 59, 60, 61, 62, 62, 63, 64, 65, 66, 66, 67, 68, 69, 70, 70, 71, 72,
    73, 74, 74, 75, 76, 77, 78, 78, 79, 80, 81, 81, 82, 83, 84, 85, 85, 87, 88, 90, 92, 93, 95, 96, 98, 99, 101, 102, 104, 105, 107, 108, 110, 111, 113, 114,
    116, 117, 118, 120, 121, 123, 125, 127, 129, 131, 134, 136, 138, 140, 142, 144, 146, 148, 150, 152, 154, 156, 158, 161, 164, 166, 169, 172, 174, 177, 180,
    182, 185, 187, 190, 192, 195, 199, 202, 205, 208, 211, 214, 217, 220, 223, 226, 230, 233, 237, 240, 243, 247, 250, 253, 257, 261, 265, 269, 272, 276, 280,
    284, 288, 292, 296, 300, 304, 309, 313, 317, 322, 326, 330, 335, 340, 344, 349, 354, 359, 364, 369, 374, 379, 384, 389, 395, 400, 406, 411, 417, 423, 429,
    435, 441, 447, 454, 461, 467, 475, 482, 489, 497, 505, 513, 522, 530, 539, 549, 559, 569, 579, 590, 602, 614, 626, 640, 654, 668, 684, 700, 717, 736, 755,
    775, 796, 819, 843, 869, 896, 925, 955, 988, 1022, 1058, 1098, 1139, 1184, 1232, 1282, 1336,
];
const AC_Q: [i16; 256] = [
    4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45,
    46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84,
    85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 104, 106, 108, 110, 112, 114, 116, 118, 120, 122, 124, 126, 128, 130, 132, 134,
    136, 138, 140, 142, 144, 146, 148, 150, 152, 155, 158, 161, 164, 167, 170, 173, 176, 179, 182, 185, 188, 191, 194, 197, 200, 203, 207, 211, 215, 219, 223,
    227, 231, 235, 239, 243, 247, 251, 255, 260, 265, 270, 275, 280, 285, 290, 295, 300, 305, 311, 317, 323, 329, 335, 341, 347, 353, 359, 366, 373, 380, 387,
    394, 401, 408, 416, 424, 432, 440, 448, 456, 465, 474, 483, 492, 501, 510, 520, 530, 540, 550, 560, 571, 582, 593, 604, 615, 627, 639, 651, 663, 676, 689,
    702, 715, 729, 743, 757, 771, 786, 801, 816, 832, 848, 864, 881, 898, 915, 933, 951, 969, 988, 1007, 1026, 1046, 1066, 1087, 1108, 1129, 1151, 1173, 1196,
    1219, 1243, 1267, 1292, 1317, 1343, 1369, 1396, 1423, 1451, 1479, 1508, 1537, 1567, 1597, 1628, 1660, 1692, 1725, 1759, 1793, 1828,
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Sizes and offsets a C compiler gives for libva 1.23's headers on x86-64 Linux.
    #[test]
    fn layout() {
        assert_eq!(size_of::<PicVp9>(), 92);
        assert_eq!(offset_of!(PicVp9, reference_frames), 4);
        assert_eq!(offset_of!(PicVp9, pic_fields), 36);
        assert_eq!(offset_of!(PicVp9, filter_level), 40);
        assert_eq!(offset_of!(PicVp9, frame_header_length_in_bytes), 44);
        assert_eq!(offset_of!(PicVp9, first_partition_size), 46);
        assert_eq!(offset_of!(PicVp9, mb_segment_tree_probs), 48);
        assert_eq!(offset_of!(PicVp9, segment_pred_probs), 55);
        assert_eq!(offset_of!(PicVp9, profile), 58);
        assert_eq!(offset_of!(PicVp9, bit_depth), 59);
        assert_eq!(offset_of!(PicVp9, va_reserved), 60);
        assert_eq!(size_of::<SegVp9>(), 36);
        assert_eq!(offset_of!(SegVp9, filter_level), 2);
        assert_eq!(offset_of!(SegVp9, luma_ac_quant_scale), 10);
        assert_eq!(offset_of!(SegVp9, chroma_dc_quant_scale), 16);
        assert_eq!(offset_of!(SegVp9, va_reserved), 20);
        assert_eq!(size_of::<SliceVp9>(), 316);
        assert_eq!(offset_of!(SliceVp9, seg_param), 12);
        assert_eq!(offset_of!(SliceVp9, va_reserved), 300);
        assert_eq!(size_of::<Image>(), 120);
        assert_eq!(offset_of!(Image, format), 4);
        assert_eq!(offset_of!(Image, buf), 52);
        assert_eq!(offset_of!(Image, width), 56);
        assert_eq!(offset_of!(Image, data_size), 60);
        assert_eq!(offset_of!(Image, num_planes), 64);
        assert_eq!(offset_of!(Image, pitches), 68);
        assert_eq!(offset_of!(Image, offsets), 80);
        assert_eq!(offset_of!(Image, component_order), 100);
        assert_eq!(size_of::<Pipeline>(), 224);
        assert_eq!(offset_of!(Pipeline, surface_region), 8);
        assert_eq!(offset_of!(Pipeline, output_region), 24);
        assert_eq!(offset_of!(Pipeline, output_background_color), 32);
        assert_eq!(offset_of!(Pipeline, filter_flags), 44);
    }
}
