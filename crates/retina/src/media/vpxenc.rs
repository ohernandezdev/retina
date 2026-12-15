//! VP8 and VP9 encoding with the statically linked libvpx (BSD-3-Clause), for WebM/MKV output.
//! FFmpeg's `libvpx-vp9` / `libvpx` options map onto the same library: `-crf`, `-b:v`,
//! `-minrate/-maxrate`, `-deadline`, `-cpu-used`, `-g`, `-row-mt`, `-tile-columns`,
//! `-lag-in-frames`, `-auto-alt-ref`. The defaults are FFmpeg's (VP9: constant quality 32
//! when no rate is given, `good` deadline, cpu-used 1); row multithreading is on by default
//! (it changes the bits a little, not the quality, and FFmpeg leaves it off).

use super::frame::Yuv;
use anyhow::{bail, Result};

/// Encoder settings, FFmpeg's names.
#[derive(Clone, Debug)]
pub struct VpxOpts {
    pub vp9: bool,
    /// -crf (0-63).
    pub crf: Option<u32>,
    /// -b:v in bit/s; 0 with -crf is constant quality.
    pub bitrate: Option<u64>,
    pub maxrate: Option<u64>,
    pub minrate: Option<u64>,
    pub bufsize: Option<u64>,
    /// -deadline / -quality: best, good, realtime.
    pub deadline: String,
    pub cpu_used: Option<i32>,
    pub keyint: Option<u32>,
    pub row_mt: Option<bool>,
    pub tile_columns: Option<i32>,
    pub lag: Option<u32>,
    pub auto_alt_ref: Option<u32>,
    pub threads: usize,
    pub qmin: Option<u32>,
    pub qmax: Option<u32>,
    /// VP9: lossless coding, adaptive quantisation mode, frame-parallel decodable streams.
    pub lossless: Option<bool>,
    pub aq_mode: Option<i32>,
    pub frame_parallel: Option<bool>,
    /// (matrix, full range) of the pictures, ISO/IEC 23091-2, signalled in VP9's header.
    pub color: (u32, bool),
}

impl Default for VpxOpts {
    fn default() -> Self {
        VpxOpts {
            vp9: true,
            crf: None,
            bitrate: None,
            maxrate: None,
            minrate: None,
            bufsize: None,
            deadline: "good".into(),
            cpu_used: None,
            keyint: None,
            row_mt: None,
            tile_columns: None,
            lag: None,
            auto_alt_ref: None,
            threads: 0,
            qmin: None,
            qmax: None,
            lossless: None,
            aq_mode: None,
            frame_parallel: None,
            color: (6, false),
        }
    }
}

/// One encoded frame: data, presentation time in the encoder's time base, key frame.
pub struct Packet {
    pub data: Vec<u8>,
    pub pts: i64,
    pub key: bool,
}

#[cfg(retina_libvpx)]
mod imp {
    use super::*;
    use std::os::raw::{c_char, c_int, c_long, c_uint, c_ulong, c_void};

    #[repr(C)]
    struct CodecCtx {
        name: *const c_char,
        iface: *const c_void,
        err: c_int,
        err_detail: *const c_char,
        init_flags: c_long,
        config: *const c_void,
        priv_: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rational {
        num: c_int,
        den: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FixedBuf {
        buf: *mut c_void,
        sz: usize,
    }

    /// `vpx_codec_enc_cfg_t` of libvpx 1.15 (504 bytes on LP64).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EncCfg {
        g_usage: c_uint,
        g_threads: c_uint,
        g_profile: c_uint,
        g_w: c_uint,
        g_h: c_uint,
        g_bit_depth: c_int,
        g_input_bit_depth: c_uint,
        g_timebase: Rational,
        g_error_resilient: c_uint,
        g_pass: c_int,
        g_lag_in_frames: c_uint,
        rc_dropframe_thresh: c_uint,
        rc_resize_allowed: c_uint,
        rc_scaled_width: c_uint,
        rc_scaled_height: c_uint,
        rc_resize_up_thresh: c_uint,
        rc_resize_down_thresh: c_uint,
        rc_end_usage: c_int,
        rc_twopass_stats_in: FixedBuf,
        rc_firstpass_mb_stats_in: FixedBuf,
        rc_target_bitrate: c_uint,
        rc_min_quantizer: c_uint,
        rc_max_quantizer: c_uint,
        rc_undershoot_pct: c_uint,
        rc_overshoot_pct: c_uint,
        rc_buf_sz: c_uint,
        rc_buf_initial_sz: c_uint,
        rc_buf_optimal_sz: c_uint,
        rc_2pass_vbr_bias_pct: c_uint,
        rc_2pass_vbr_minsection_pct: c_uint,
        rc_2pass_vbr_maxsection_pct: c_uint,
        rc_2pass_vbr_corpus_complexity: c_uint,
        kf_mode: c_int,
        kf_min_dist: c_uint,
        kf_max_dist: c_uint,
        rest: [u8; 504 - 172],
    }

    #[repr(C)]
    struct Image {
        fmt: c_int,
        cs: c_int,
        range: c_int,
        w: c_uint,
        h: c_uint,
        bit_depth: c_uint,
        d_w: c_uint,
        d_h: c_uint,
        r_w: c_uint,
        r_h: c_uint,
        x_chroma_shift: c_uint,
        y_chroma_shift: c_uint,
        planes: [*mut u8; 4],
        stride: [c_int; 4],
        bps: c_int,
        user_priv: *mut c_void,
        img_data: *mut u8,
        img_data_owner: c_int,
        self_allocd: c_int,
        fb_priv: *mut c_void,
    }

    #[repr(C)]
    struct FramePkt {
        buf: *mut c_void,
        sz: usize,
        pts: i64,
        duration: c_ulong,
        flags: u32,
    }

    #[repr(C)]
    struct CxPkt {
        kind: c_int,
        // 8-byte aligned union.
        data: FramePkt,
    }

    extern "C" {
        fn vpx_codec_vp9_cx() -> *const c_void;
        fn vpx_codec_vp8_cx() -> *const c_void;
        fn vpx_codec_enc_config_default(iface: *const c_void, cfg: *mut EncCfg, usage: c_uint) -> c_int;
        fn vpx_codec_enc_init_ver(ctx: *mut CodecCtx, iface: *const c_void, cfg: *const EncCfg, flags: c_long, ver: c_int) -> c_int;
        fn vpx_codec_encode(ctx: *mut CodecCtx, img: *const Image, pts: i64, duration: c_ulong, flags: c_long, deadline: c_ulong) -> c_int;
        fn vpx_codec_get_cx_data(ctx: *mut CodecCtx, iter: *mut *const c_void) -> *const CxPkt;
        fn vpx_codec_destroy(ctx: *mut CodecCtx) -> c_int;
        fn vpx_codec_control_(ctx: *mut CodecCtx, ctrl_id: c_int, ...) -> c_int;
        fn vpx_codec_error_detail(ctx: *const CodecCtx) -> *const c_char;
    }

    const ABI: c_int = 37;
    const FMT_I420: c_int = 0x102;
    const CX_FRAME_PKT: c_int = 0;
    const FRAME_IS_KEY: u32 = 1;
    const RC_VBR: c_int = 0;
    const RC_CBR: c_int = 1;
    const RC_CQ: c_int = 2;
    const RC_Q: c_int = 3;
    const CPUUSED: c_int = 13;
    const AUTOALTREF: c_int = 14;
    const CQ_LEVEL: c_int = 25;
    const TILE_COLUMNS: c_int = 33;
    const LOSSLESS: c_int = 32;
    const FRAME_PARALLEL: c_int = 35;
    const AQ_MODE: c_int = 36;
    const FORCE_KEY: c_long = 1;
    const ROW_MT: c_int = 55;
    const COLOR_SPACE: c_int = 46;
    const COLOR_RANGE: c_int = 51;

    pub struct VpxEnc {
        ctx: Box<CodecCtx>,
        w: usize,
        h: usize,
        deadline: c_ulong,
        /// vpx_color_space_t and vpx_color_range_t of the pictures.
        cs: c_int,
        range: c_int,
        out: Vec<Packet>,
        key_next: bool,
    }

    // SAFETY: the context is owned by this value and only used through `&mut self`.
    unsafe impl Send for VpxEnc {}

    impl Drop for VpxEnc {
        fn drop(&mut self) {
            // SAFETY: a live encoder, destroyed once.
            unsafe { vpx_codec_destroy(&mut *self.ctx) };
        }
    }

    impl VpxEnc {
        /// `tb`: the time base of the timestamps given to [`VpxEnc::push`] (num, den).
        pub fn new(w: usize, h: usize, tb: (i32, i32), o: &VpxOpts) -> Result<VpxEnc> {
            if w == 0 || h == 0 || w > 16384 || h > 16384 {
                bail!("VP9 output size {w}x{h} is out of range");
            }
            // SAFETY: static interface pointers.
            let iface = unsafe {
                if o.vp9 {
                    vpx_codec_vp9_cx()
                } else {
                    vpx_codec_vp8_cx()
                }
            };
            // SAFETY: EncCfg is the exact size of vpx_codec_enc_cfg_t; libvpx fills it.
            let mut cfg: EncCfg = unsafe { std::mem::zeroed() };
            let r = unsafe { vpx_codec_enc_config_default(iface, &mut cfg, 0) };
            if r != 0 {
                bail!("libvpx: no default encoder configuration (error {r})");
            }
            cfg.g_w = w as c_uint;
            cfg.g_h = h as c_uint;
            cfg.g_timebase = Rational { num: tb.0, den: tb.1 };
            let threads = if o.threads > 0 { o.threads } else { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) };
            cfg.g_threads = threads.clamp(1, 64) as c_uint;
            if let Some(l) = o.lag {
                cfg.g_lag_in_frames = l.min(25);
            }
            // Rate control as FFmpeg's libvpxenc sets it.
            let br = o.bitrate.unwrap_or(0);
            let (mode, cq) = match (o.crf, br) {
                (Some(c), 0) if o.vp9 => (RC_Q, Some(c)),
                (Some(c), _) => (RC_CQ, Some(c)),
                (None, 0) if o.vp9 => (RC_Q, Some(32)),
                (None, 0) => (RC_VBR, None),
                (None, _) if o.minrate.is_some() && o.minrate == o.maxrate && o.maxrate == o.bitrate => (RC_CBR, None),
                (None, _) => (RC_VBR, None),
            };
            cfg.rc_end_usage = mode;
            if br > 0 {
                cfg.rc_target_bitrate = (br / 1000).max(1) as c_uint;
            } else if mode == RC_VBR {
                // FFmpeg's default -b 200k.
                cfg.rc_target_bitrate = 200;
            }
            if let Some(q) = cq {
                if q > 63 {
                    bail!("-crf for libvpx is 0 to 63, got {q}");
                }
                if mode == RC_Q && (o.qmin.is_some() || o.qmax.is_some()) {
                    cfg.rc_min_quantizer = o.qmin.unwrap_or(cfg.rc_min_quantizer);
                    cfg.rc_max_quantizer = o.qmax.unwrap_or(cfg.rc_max_quantizer);
                }
            }
            if let Some(b) = o.bufsize.filter(|_| br > 0) {
                cfg.rc_buf_sz = (b * 1000 / br.max(1)) as c_uint;
                cfg.rc_buf_initial_sz = cfg.rc_buf_sz * 5 / 6;
                cfg.rc_buf_optimal_sz = cfg.rc_buf_sz * 5 / 6;
            }
            if let Some(k) = o.keyint {
                cfg.kf_max_dist = k.max(1);
            }
            let mut ctx = Box::new(CodecCtx {
                name: std::ptr::null(),
                iface: std::ptr::null(),
                err: 0,
                err_detail: std::ptr::null(),
                init_flags: 0,
                config: std::ptr::null(),
                priv_: std::ptr::null_mut(),
            });
            // SAFETY: valid context and configuration; libvpx copies the configuration.
            let r = unsafe { vpx_codec_enc_init_ver(&mut *ctx, iface, &cfg, 0, ABI) };
            if r != 0 {
                bail!("libvpx: cannot open the encoder (error {r})");
            }
            let cs = match o.color.0 {
                1 => 2,
                9 | 10 => 5,
                _ => 1,
            };
            let mut e = VpxEnc { ctx, w, h, deadline: 0, cs, range: o.color.1 as c_int, out: vec![], key_next: false };
            let cpu = o.cpu_used.unwrap_or(1);
            e.deadline = match o.deadline.as_str() {
                "best" => 0,
                "realtime" | "rt" => 1,
                _ => 1_000_000,
            };
            e.control(CPUUSED, cpu)?;
            if let Some(q) = cq {
                e.control(CQ_LEVEL, q as c_int)?;
            }
            if let Some(a) = o.auto_alt_ref {
                e.control(AUTOALTREF, a as c_int)?;
            }
            if o.vp9 {
                e.control(COLOR_SPACE, cs)?;
                e.control(COLOR_RANGE, o.color.1 as c_int)?;
                e.control(ROW_MT, o.row_mt.unwrap_or(true) as c_int)?;
                if let Some(t) = o.tile_columns {
                    e.control(TILE_COLUMNS, t)?;
                }
                for (id, v) in [(LOSSLESS, o.lossless.map(c_int::from)), (AQ_MODE, o.aq_mode), (FRAME_PARALLEL, o.frame_parallel.map(c_int::from))] {
                    if let Some(v) = v {
                        e.control(id, v)?;
                    }
                }
            }
            Ok(e)
        }

        fn control(&mut self, id: c_int, v: c_int) -> Result<()> {
            // SAFETY: a live encoder; these controls take one int.
            let r = unsafe { vpx_codec_control_(&mut *self.ctx, id, v) };
            if r != 0 {
                bail!("libvpx: control {id} = {v} failed (error {r})");
            }
            Ok(())
        }

        fn check(&self, r: c_int, what: &str) -> Result<()> {
            if r == 0 {
                return Ok(());
            }
            // SAFETY: a live encoder; the detail string is owned by libvpx (or null).
            let d = unsafe { vpx_codec_error_detail(&*self.ctx) };
            let detail = if d.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(d) }.to_string_lossy().into_owned() };
            bail!("libvpx {what}: error {r} {detail}")
        }

        fn collect(&mut self) {
            let mut iter: *const c_void = std::ptr::null();
            loop {
                // SAFETY: a live encoder; packets stay valid until the next encode call.
                let p = unsafe { vpx_codec_get_cx_data(&mut *self.ctx, &mut iter) };
                if p.is_null() {
                    return;
                }
                // SAFETY: a packet of the frame kind holds `sz` bytes at `buf`.
                unsafe {
                    let p = &*p;
                    if p.kind == CX_FRAME_PKT {
                        let d = std::slice::from_raw_parts(p.data.buf as *const u8, p.data.sz).to_vec();
                        self.out.push(Packet { data: d, pts: p.data.pts, key: p.data.flags & FRAME_IS_KEY != 0 });
                    }
                }
            }
        }

        /// Make the next picture a key frame.
        pub fn force_key(&mut self) {
            self.key_next = true;
        }

        /// Encode a picture shown at `pts` for `dur` (encoder time base).
        pub fn push(&mut self, y: &Yuv, pts: i64, dur: i64) -> Result<()> {
            if y.w != self.w || y.h != self.h {
                bail!("frame is {}x{}, the stream is {}x{}", y.w, y.h, self.w, self.h);
            }
            let cw = y.w.div_ceil(2);
            if y.y.len() < y.w * y.h || y.u.len() < cw * y.h.div_ceil(2) || y.v.len() < cw * y.h.div_ceil(2) {
                bail!("frame planes are too small for {}x{}", y.w, y.h);
            }
            let img = Image {
                fmt: FMT_I420,
                cs: self.cs,
                range: self.range,
                w: y.w as c_uint,
                h: y.h as c_uint,
                bit_depth: 8,
                d_w: y.w as c_uint,
                d_h: y.h as c_uint,
                r_w: y.w as c_uint,
                r_h: y.h as c_uint,
                x_chroma_shift: 1,
                y_chroma_shift: 1,
                planes: [y.y.as_ptr() as *mut u8, y.u.as_ptr() as *mut u8, y.v.as_ptr() as *mut u8, std::ptr::null_mut()],
                stride: [y.w as c_int, cw as c_int, cw as c_int, 0],
                bps: 12,
                user_priv: std::ptr::null_mut(),
                img_data: std::ptr::null_mut(),
                img_data_owner: 0,
                self_allocd: 0,
                fb_priv: std::ptr::null_mut(),
            };
            // SAFETY: the image points at planes that outlive the call (libvpx copies them).
            let r = unsafe { vpx_codec_encode(&mut *self.ctx, &img, pts, dur.max(1) as c_ulong, if self.key_next { FORCE_KEY } else { 0 }, self.deadline) };
            self.key_next = false;
            self.check(r, "encode")?;
            self.collect();
            Ok(())
        }

        /// Flush the encoder and return every packet in decoding order.
        pub fn finish(mut self) -> Result<Vec<Packet>> {
            loop {
                let before = self.out.len();
                // SAFETY: a null image flushes the encoder.
                let r = unsafe { vpx_codec_encode(&mut *self.ctx, std::ptr::null(), 0, 1, 0, self.deadline) };
                self.check(r, "flush")?;
                self.collect();
                if self.out.len() == before {
                    break;
                }
            }
            Ok(std::mem::take(&mut self.out))
        }

        /// Packets ready so far (decoding order).
        pub fn take(&mut self) -> Vec<Packet> {
            std::mem::take(&mut self.out)
        }
    }

    #[test]
    fn layout() {
        assert_eq!(std::mem::size_of::<EncCfg>(), 504);
        assert_eq!(std::mem::offset_of!(EncCfg, rc_end_usage), 72);
        assert_eq!(std::mem::offset_of!(EncCfg, rc_target_bitrate), 112);
        assert_eq!(std::mem::offset_of!(EncCfg, kf_max_dist), 168);
        assert_eq!(std::mem::offset_of!(EncCfg, rc_buf_sz), 132);
        assert_eq!(std::mem::size_of::<Image>(), 136);
        assert_eq!(std::mem::offset_of!(CxPkt, data), 8);
    }
}

#[cfg(retina_libvpx)]
pub use imp::VpxEnc;

/// Without libvpx (Windows builds), VP8/VP9 output is unavailable.
#[cfg(not(retina_libvpx))]
pub struct VpxEnc;

#[cfg(not(retina_libvpx))]
impl VpxEnc {
    pub fn new(_w: usize, _h: usize, _tb: (i32, i32), _o: &VpxOpts) -> Result<VpxEnc> {
        Err(crate::ff::args::unsupported("VP8/VP9 encoding needs libvpx, which this build does not include (write .mp4)"))
    }
    pub fn force_key(&mut self) {}
    pub fn push(&mut self, _y: &Yuv, _pts: i64, _dur: i64) -> Result<()> {
        bail!("no libvpx")
    }
    pub fn finish(self) -> Result<Vec<Packet>> {
        bail!("no libvpx")
    }
    pub fn take(&mut self) -> Vec<Packet> {
        vec![]
    }
}
