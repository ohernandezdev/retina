//! OpenH264's encoder through its C interface, with the settings the `openh264` crate does not
//! expose: CABAC (Main profile), several slices encoded on threads, rate control with a maximum
//! bit rate, complexity, adaptive quantisation and scene-change key frames. Used for the
//! FFmpeg-compatible `-c:v libx264` output (see [`super::encode::H264Writer::with_params`]).

use super::frame::Yuv;
use anyhow::{anyhow, bail, Result};
use openh264_sys2 as sys;
use std::os::raw::c_int;

/// Rate control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rc {
    /// One quantiser for every frame (the quality knob, -crf/-qp).
    Qp(u8),
    /// Quality mode around a quantiser: adaptive quantisation and frame-level QP changes.
    Quality(u8),
    /// A target bit rate (b/s) with an optional maximum.
    Bitrate { target: u32, max: Option<u32> },
}

#[derive(Clone, Debug)]
pub struct Params {
    pub width: usize,
    pub height: usize,
    pub fps: f64,
    pub rc: Rc,
    /// Key frame every this many frames (0: only the first).
    pub keyint: u32,
    pub cabac: bool,
    /// Worker threads (slices are split across them); 1: one slice.
    pub threads: usize,
    /// 0 low, 1 medium, 2 high.
    pub complexity: u8,
    pub aq: bool,
    pub scene_cut: bool,
    pub ref_frames: u8,
    /// (matrix, full range) for the VUI, ISO/IEC 23091-2.
    pub color: (u32, bool),
    /// Primaries and transfer for the VUI when they are not the matrix's own.
    pub prim_trc: (Option<u8>, Option<u8>),
    /// Lowest and highest quantiser.
    pub qp_range: (u8, u8),
}

pub struct RawEnc {
    enc: *mut sys::ISVCEncoder,
    w: usize,
    h: usize,
    info: Box<sys::SFrameBSInfo>,
}

// SAFETY: the encoder is owned by this value and only used through `&mut self`.
unsafe impl Send for RawEnc {}

impl Drop for RawEnc {
    fn drop(&mut self) {
        // SAFETY: a live encoder created by WelsCreateSVCEncoder, destroyed once.
        unsafe {
            if let Some(u) = (**self.enc).Uninitialize {
                u(self.enc);
            }
            sys::source::APILoader::WelsDestroySVCEncoder(self.enc);
        }
    }
}

impl RawEnc {
    pub fn new(p: &Params) -> Result<RawEnc> {
        let (w, h) = (p.width, p.height);
        if w % 2 != 0 || h % 2 != 0 || w < 16 || h < 16 {
            bail!("H.264 output needs an even size of at least 16x16, got {w}x{h}");
        }
        if w.max(h) > 3840 || w.min(h) > 2160 {
            bail!("H.264 output is limited to 3840x2160, got {w}x{h}");
        }
        let mut enc: *mut sys::ISVCEncoder = std::ptr::null_mut();
        // SAFETY: plain constructor; checked below.
        let r = unsafe { sys::source::APILoader::WelsCreateSVCEncoder(&mut enc) };
        if r != 0 || enc.is_null() {
            bail!("OpenH264: cannot create the encoder ({r})");
        }
        let mut me = RawEnc { enc, w, h, info: Box::default() };
        let mut q: sys::SEncParamExt = Default::default();
        // SAFETY: a live encoder; the vtable functions exist in this OpenH264.
        unsafe {
            let get = (**enc).GetDefaultParams.ok_or_else(|| anyhow!("OpenH264: no GetDefaultParams"))?;
            get(enc, &mut q);
        }
        let fps = if p.fps.is_finite() && p.fps > 0.0 { p.fps } else { 30.0 };
        q.iUsageType = sys::CAMERA_VIDEO_REAL_TIME;
        q.iPicWidth = w as c_int;
        q.iPicHeight = h as c_int;
        q.fMaxFrameRate = fps as f32;
        q.iSpatialLayerNum = 1;
        q.iTemporalLayerNum = 1;
        q.iComplexityMode = match p.complexity {
            0 => sys::LOW_COMPLEXITY,
            1 => sys::MEDIUM_COMPLEXITY,
            _ => sys::HIGH_COMPLEXITY,
        };
        q.uiIntraPeriod = p.keyint;
        q.iNumRefFrame = p.ref_frames.max(1) as c_int;
        q.eSpsPpsIdStrategy = sys::CONSTANT_ID;
        q.iEntropyCodingModeFlag = p.cabac as c_int;
        q.bEnableFrameSkip = false;
        q.iMinQp = p.qp_range.0 as c_int;
        q.iMaxQp = p.qp_range.1 as c_int;
        q.iMultipleThreadIdc = p.threads.clamp(1, 16) as u16;
        q.bUseLoadBalancing = false;
        q.iLoopFilterDisableIdc = 0;
        q.bEnableDenoise = false;
        q.bEnableBackgroundDetection = false;
        q.bEnableAdaptiveQuant = p.aq;
        q.bEnableSceneChangeDetect = p.scene_cut;
        q.bEnableLongTermReference = false;
        q.iMaxBitrate = sys::UNSPECIFIED_BIT_RATE as c_int;
        match p.rc {
            Rc::Qp(qp) => {
                q.iRCMode = sys::RC_OFF_MODE;
                q.iMinQp = qp as c_int;
                q.iMaxQp = qp as c_int;
                q.iTargetBitrate = 0;
            }
            Rc::Quality(qp) => {
                q.iRCMode = sys::RC_QUALITY_MODE;
                q.iTargetBitrate = 0;
                q.iMinQp = (qp as c_int - 4).max(p.qp_range.0 as c_int);
                q.iMaxQp = (qp as c_int + 6).min(p.qp_range.1 as c_int);
            }
            Rc::Bitrate { target, max } => {
                // OpenH264's quality mode with a target rate: the same file size (within 1 %
                // at 500k-4M), but its bitrate mode starves the pictures after a key frame
                // (100-byte frames, 26.8 dB against x264's 35 on the encode-bitrate-capped
                // clips); quality mode keeps them at 32.5.
                q.iRCMode = sys::RC_QUALITY_MODE;
                q.iTargetBitrate = target.min(i32::MAX as u32) as c_int;
                if let Some(m) = max {
                    q.iMaxBitrate = m.max(target).min(i32::MAX as u32) as c_int;
                }
            }
        }
        let l = &mut q.sSpatialLayers[0];
        l.iVideoWidth = w as c_int;
        l.iVideoHeight = h as c_int;
        l.fFrameRate = fps as f32;
        l.iSpatialBitrate = q.iTargetBitrate;
        l.iMaxSpatialBitrate = q.iMaxBitrate;
        l.uiProfileIdc = if p.cabac { sys::PRO_MAIN } else { sys::PRO_BASELINE };
        l.uiLevelIdc = sys::LEVEL_UNKNOWN;
        if let Rc::Qp(qp) = p.rc {
            l.iDLayerQp = qp as c_int;
        }
        let slices = if p.threads > 1 { p.threads.min(h / 16).clamp(1, 16) } else { 1 };
        l.sSliceArgument.uiSliceMode = if slices > 1 { sys::SM_FIXEDSLCNUM_SLICE } else { sys::SM_SINGLE_SLICE };
        l.sSliceArgument.uiSliceNum = slices as u32;
        let (prim, trc) = match p.color.0 {
            1 => (1u8, 1u8),
            9 | 10 => (9, 14),
            _ => (6, 6),
        };
        let (prim, trc) = (p.prim_trc.0.unwrap_or(prim), p.prim_trc.1.unwrap_or(trc));
        l.bVideoSignalTypePresent = true;
        l.uiVideoFormat = 5;
        l.bFullRange = p.color.1;
        l.bColorDescriptionPresent = true;
        l.uiColorPrimaries = prim;
        l.uiTransferCharacteristics = trc;
        l.uiColorMatrix = match p.color.0 {
            1 => 1,
            9 | 10 => 9,
            _ => 6,
        };
        // SAFETY: a live encoder and a filled parameter block.
        unsafe {
            let mut level: c_int = sys::WELS_LOG_QUIET as c_int;
            let set = (**enc).SetOption.ok_or_else(|| anyhow!("OpenH264: no SetOption"))?;
            set(enc, sys::ENCODER_OPTION_TRACE_LEVEL, &mut level as *mut c_int as *mut _);
            let init = (**enc).InitializeExt.ok_or_else(|| anyhow!("OpenH264: no InitializeExt"))?;
            let r = init(enc, &q);
            if r != 0 {
                bail!("OpenH264: the encoder refused its settings ({r})");
            }
            let mut fmt: c_int = sys::videoFormatI420 as c_int;
            set(enc, sys::ENCODER_OPTION_DATAFORMAT, &mut fmt as *mut c_int as *mut _);
        }
        me.w = w;
        me.h = h;
        Ok(me)
    }

    /// Make the next picture an IDR.
    pub fn force_key(&mut self) -> Result<()> {
        // SAFETY: a live encoder.
        let r = unsafe {
            let f = (**self.enc).ForceIntraFrame.ok_or_else(|| anyhow!("OpenH264: no ForceIntraFrame"))?;
            f(self.enc, true)
        };
        if r != 0 {
            bail!("OpenH264: cannot force a key frame ({r})");
        }
        Ok(())
    }

    /// Encode one picture; returns its NAL units (start codes stripped) and whether it is IDR.
    pub fn encode(&mut self, y: &Yuv, ms: i64) -> Result<(Vec<Vec<u8>>, bool)> {
        if y.w != self.w || y.h != self.h {
            bail!("frame is {}x{}, the stream is {}x{}", y.w, y.h, self.w, self.h);
        }
        let cw = y.w.div_ceil(2);
        if y.y.len() < y.w * y.h || y.u.len() < cw * y.h.div_ceil(2) || y.v.len() < cw * y.h.div_ceil(2) {
            bail!("frame planes are too small for {}x{}", y.w, y.h);
        }
        let src = sys::SSourcePicture {
            iColorFormat: sys::videoFormatI420 as c_int,
            iStride: [y.w as c_int, cw as c_int, cw as c_int, 0],
            pData: [y.y.as_ptr() as *mut u8, y.u.as_ptr() as *mut u8, y.v.as_ptr() as *mut u8, std::ptr::null_mut()],
            iPicWidth: y.w as c_int,
            iPicHeight: y.h as c_int,
            uiTimeStamp: ms,
            bPsnrY: false,
            bPsnrU: false,
            bPsnrV: false,
        };
        // SAFETY: a live encoder; the source planes outlive the call; `info` is ours.
        let r = unsafe {
            let e = (**self.enc).EncodeFrame.ok_or_else(|| anyhow!("OpenH264: no EncodeFrame"))?;
            e(self.enc, &src, &mut *self.info)
        };
        if r != 0 {
            bail!("OpenH264 encode: error {r}");
        }
        let mut nals = vec![];
        let info = &*self.info;
        for li in 0..info.iLayerNum.clamp(0, 128) as usize {
            let l = &info.sLayerInfo[li];
            let mut off = 0usize;
            for n in 0..l.iNalCount.max(0) as usize {
                // SAFETY: OpenH264 gives iNalCount lengths and a buffer holding them in order.
                let len = unsafe { *l.pNalLengthInByte.add(n) }.max(0) as usize;
                let nal = unsafe { std::slice::from_raw_parts(l.pBsBuf.add(off), len) };
                off += len;
                let body = if nal.starts_with(&[0, 0, 0, 1]) {
                    &nal[4..]
                } else if nal.starts_with(&[0, 0, 1]) {
                    &nal[3..]
                } else {
                    nal
                };
                if !body.is_empty() {
                    nals.push(body.to_vec());
                }
            }
        }
        Ok((nals, info.eFrameType == sys::videoFrameTypeIDR))
    }
}
