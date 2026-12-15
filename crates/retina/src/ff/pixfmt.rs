//! `-pix_fmt` on an output: the pixel layouts Retina writes, and their bytes.
//!
//! Retina's frames are 8-bit 4:2:0 YUV, RGB24, RGBA or gray. An output asked for another
//! layout gets the frame converted as FFmpeg's swscale converts it; a layout Retina cannot
//! write is refused, never ignored.

use super::filter::{Img, Pix};
use anyhow::{bail, Result};

/// Every pixel format name FFmpeg 8 knows (`ffmpeg -pix_fmts`): a name outside it is a typo,
/// refused as FFmpeg refuses it.
const FFMPEG_PIX_FMTS: &str = "yuv420p yuyv422 rgb24 bgr24 yuv422p yuv444p yuv410p yuv411p gray monow monob pal8 yuvj420p yuvj422p yuvj444p uyvy422 uyyvyy411 bgr8 bgr4 bgr4_byte rgb8 rgb4 rgb4_byte nv12 nv21 argb rgba abgr bgra gray16be gray16le yuv440p yuvj440p yuva420p rgb48be rgb48le rgb565be rgb565le rgb555be rgb555le bgr565be bgr565le bgr555be bgr555le vaapi yuv420p16le yuv420p16be yuv422p16le yuv422p16be yuv444p16le yuv444p16be dxva2_vld rgb444le rgb444be bgr444le bgr444be ya8 bgr48be bgr48le yuv420p9be yuv420p9le yuv420p10be yuv420p10le yuv422p10be yuv422p10le yuv444p9be yuv444p9le yuv444p10be yuv444p10le yuv422p9be yuv422p9le gbrp gbrp9be gbrp9le gbrp10be gbrp10le gbrp16be gbrp16le yuva422p yuva444p yuva420p9be yuva420p9le yuva422p9be yuva422p9le yuva444p9be yuva444p9le yuva420p10be yuva420p10le yuva422p10be yuva422p10le yuva444p10be yuva444p10le yuva420p16be yuva420p16le yuva422p16be yuva422p16le yuva444p16be yuva444p16le vdpau xyz12le xyz12be nv16 nv20le nv20be rgba64be rgba64le bgra64be bgra64le yvyu422 ya16be ya16le gbrap gbrap16be gbrap16le qsv mmal d3d11va_vld cuda 0rgb rgb0 0bgr bgr0 yuv420p12be yuv420p12le yuv420p14be yuv420p14le yuv422p12be yuv422p12le yuv422p14be yuv422p14le yuv444p12be yuv444p12le yuv444p14be yuv444p14le gbrp12be gbrp12le gbrp14be gbrp14le yuvj411p bayer_bggr8 bayer_rggb8 bayer_gbrg8 bayer_grbg8 bayer_bggr16le bayer_bggr16be bayer_rggb16le bayer_rggb16be bayer_gbrg16le bayer_gbrg16be bayer_grbg16le bayer_grbg16be yuv440p10le yuv440p10be yuv440p12le yuv440p12be ayuv64le ayuv64be videotoolbox_vld p010le p010be gbrap12be gbrap12le gbrap10be gbrap10le mediacodec gray12be gray12le gray10be gray10le p016le p016be d3d11 gray9be gray9le gbrpf32be gbrpf32le gbrapf32be gbrapf32le drm_prime opencl gray14be gray14le grayf32be grayf32le yuva422p12be yuva422p12le yuva444p12be yuva444p12le nv24 nv42 vulkan y210be y210le x2rgb10le x2rgb10be x2bgr10le x2bgr10be p210be p210le p410be p410le p216be p216le p416be p416le vuya rgbaf16be rgbaf16le vuyx p012le p012be y212be y212le xv30be xv30le xv36be xv36le rgbf32be rgbf32le rgbaf32be rgbaf32le p212be p212le p412be p412le gbrap14be gbrap14le d3d12 ayuv uyva vyu444 v30xbe v30xle rgbf16be rgbf16le rgba128be rgba128le rgb96be rgb96le y216be y216le xv48be xv48le gbrpf16be gbrpf16le gbrapf16be gbrapf16le grayf16be grayf16le amf gray32be gray32le yaf32be yaf32le yaf16be yaf16le gbrap32be gbrap32le yuv444p10msbbe yuv444p10msble yuv444p12msbbe yuv444p12msble gbrp10msbbe gbrp10msble gbrp12msbbe gbrp12msble ohcodec";

/// `name` as one of FFmpeg's pixel format names.
pub fn ffmpeg_name(name: &str) -> Option<&'static str> {
    FFMPEG_PIX_FMTS.split(' ').find(|k| *k == name)
}

/// What a raw output (rawvideo, md5, framemd5) writes when no -pix_fmt says it: the format the
/// graph ends in, as FFmpeg's rawvideo keeps it. A format Retina cannot write is refused.
/// Retina's frames hold 8-bit 4:2:0: more than that has to be asked for in it, because a reader
/// of raw bytes counts on their number.
pub fn native(info: &super::filter::VInfo) -> Result<OutPix> {
    if let (Some(what), None) = (info.reduced(), info.named) {
        return Err(super::args::unsupported(format!(
            "the pictures are {what}, which FFmpeg writes as they are and Retina reads as 8-bit 4:2:0: add -pix_fmt yuv420p"
        )));
    }
    match info.named {
        Some((name, pix)) if pix == info.pix => OutPix::parse(name).map_err(|e| match e.downcast_ref::<super::args::Unsupported>() {
            Some(_) => super::args::unsupported(format!("raw output in the filtergraph's pixel format '{name}' ({SUPPORTED} can be written; add -pix_fmt)")),
            None => e,
        }),
        _ => Ok(match info.pix {
            Pix::Rgb24 => OutPix::Rgb24,
            Pix::Rgba if info.yuva => OutPix::Yuva420p,
            Pix::Rgba => OutPix::Rgba,
            Pix::Gray => OutPix::Gray,
            Pix::Yuv420p => OutPix::Yuv420p,
        }),
    }
}

/// The layouts `-pix_fmt` can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutPix {
    Yuv420p,
    /// 4:2:0 and the alpha plane.
    Yuva420p,
    /// Full-range 4:2:0 (FFmpeg's deprecated JPEG name): the same samples as `yuv420p` here.
    Yuvj420p,
    /// 4:2:0, 10 bits in 16-bit little-endian words.
    Yuv420p10le,
    Yuv444p,
    /// 4:2:0 with the chroma planes interleaved (U, V).
    Nv12,
    Rgb24,
    Rgba,
    Gray,
}

pub const SUPPORTED: &str = "yuv420p, yuva420p, yuvj420p, yuv420p10le, yuv444p, nv12, rgb24, rgba, gray";

impl OutPix {
    pub fn name(&self) -> &'static str {
        match self {
            OutPix::Yuv420p => "yuv420p",
            OutPix::Yuva420p => "yuva420p",
            OutPix::Yuvj420p => "yuvj420p",
            OutPix::Yuv420p10le => "yuv420p10le",
            OutPix::Yuv444p => "yuv444p",
            OutPix::Nv12 => "nv12",
            OutPix::Rgb24 => "rgb24",
            OutPix::Rgba => "rgba",
            OutPix::Gray => "gray",
        }
    }

    /// FFmpeg's name to a layout. A name FFmpeg does not know fails as FFmpeg fails; a known
    /// one Retina does not write is unsupported.
    pub fn parse(name: &str) -> Result<OutPix> {
        Ok(match name {
            "yuv420p" => OutPix::Yuv420p,
            "yuva420p" => OutPix::Yuva420p,
            "yuvj420p" => OutPix::Yuvj420p,
            "yuv420p10le" | "yuv420p10" => OutPix::Yuv420p10le,
            "yuv444p" => OutPix::Yuv444p,
            "nv12" => OutPix::Nv12,
            "rgb24" => OutPix::Rgb24,
            "rgba" => OutPix::Rgba,
            "gray" | "gray8" | "y8" => OutPix::Gray,
            n if FFMPEG_PIX_FMTS.split(' ').any(|k| k == n) => {
                return Err(super::args::unsupported(format!("-pix_fmt {n} is not supported ({SUPPORTED} are)")));
            }
            n => bail!("Unknown pixel format requested: {n}."),
        })
    }

    /// The frame layout Retina converts to before writing these bytes.
    fn base(&self) -> Pix {
        match self {
            OutPix::Rgb24 => Pix::Rgb24,
            OutPix::Rgba | OutPix::Yuva420p => Pix::Rgba,
            OutPix::Gray => Pix::Gray,
            _ => Pix::Yuv420p,
        }
    }

    /// Refuse layouts whose samples Retina does not have: FFmpeg writes a 10-bit source's
    /// own 10 bits to `yuv420p10le`, Retina's frames keep 8 of them.
    pub fn check_depth(&self, depth: u32) -> Result<()> {
        if *self == OutPix::Yuv420p10le && depth > 8 {
            return Err(super::args::unsupported(format!(
                "-pix_fmt yuv420p10le on a {depth}-bit source: Retina decodes to 8 bits, so the low bits FFmpeg writes are not available (use yuv420p)"
            )));
        }
        Ok(())
    }
}

/// The picture's bytes in `op`, as FFmpeg's rawvideo encoder lays them out.
pub fn bytes(img: &Img, op: OutPix, full: bool, matrix: u32) -> Vec<u8> {
    let converted;
    let f = if img.pix() == op.base() {
        img
    } else {
        let mut c = img.clone();
        super::filters::convert_img(&mut c, op.base(), full, matrix);
        converted = c;
        &converted
    };
    match (op, f) {
        (OutPix::Yuva420p, Img::Packed { data, w, h, .. }) => {
            let rgb: Vec<u8> = data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            let y = super::scale::rgb_to_yuv(&rgb, *w, *h, full, matrix);
            [&y.y[..], &y.u, &y.v, &data.iter().skip(3).step_by(4).copied().collect::<Vec<u8>>()].concat()
        }
        (OutPix::Rgb24 | OutPix::Rgba | OutPix::Gray, Img::Packed { data, .. }) => data.clone(),
        (_, Img::Yuv(y)) => {
            let mut out = Vec::with_capacity(y.y.len() * 3);
            match op {
                OutPix::Yuv420p10le => {
                    // swscale widens 8 to 10 bits by a shift.
                    for p in [&y.y, &y.u, &y.v] {
                        out.extend(p.iter().flat_map(|&v| ((v as u16) << 2).to_le_bytes()));
                    }
                }
                OutPix::Nv12 => {
                    out.extend_from_slice(&y.y);
                    out.extend(y.u.iter().zip(&y.v).flat_map(|(&u, &v)| [u, v]));
                }
                OutPix::Yuv444p => {
                    let (w, h) = (y.w, y.h);
                    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                    out.extend_from_slice(&y.y);
                    for p in [&y.u, &y.v] {
                        out.extend(chroma_444(p, cw, ch, w, h));
                    }
                }
                OutPix::Yuvj420p if !full => {
                    // Limited to full range, as swscale widens it (see `ycbcr_full`).
                    let (ly, lc) = full_range_luts();
                    out.extend(y.y.iter().map(|&v| ly[v as usize]));
                    out.extend(y.u.iter().map(|&v| lc[v as usize]));
                    out.extend(y.v.iter().map(|&v| lc[v as usize]));
                }
                _ => {
                    out.extend_from_slice(&y.y);
                    out.extend_from_slice(&y.u);
                    out.extend_from_slice(&y.v);
                }
            }
            out
        }
        (_, Img::Packed { data, .. }) => data.clone(),
    }
}

/// A 4:2:0 chroma plane upsampled to the luma grid with swscale's default (bicubic) kernel:
/// within one level of FFmpeg's (1 % of the chroma samples differ by 1 on the test footage).
fn chroma_444(p: &[u8], cw: usize, ch: usize, w: usize, h: usize) -> Vec<u8> {
    super::scale::plane(p, cw, ch, cw, w, h, super::scale::Kernel::Bicubic, (0.0, 0.0))
}

/// Limited-range luma and chroma to full range, as swscale's range conversion does it on its
/// 15-bit intermediates (`lumRangeToJpeg`, `chrRangeToJpeg`) before the output rounding.
fn full_range_luts() -> ([u8; 256], [u8; 256]) {
    let ly: [u8; 256] = std::array::from_fn(|v| ((((((v as i64) << 7).min(30189) * 19077 - 39057361) >> 14) + 64) >> 7).clamp(0, 255) as u8);
    let lc: [u8; 256] = std::array::from_fn(|v| ((((((v as i64) << 7).min(30775) * 4663 - 9289992) >> 12) + 1) >> 7).clamp(0, 255) as u8);
    (ly, lc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::frame::Yuv;

    fn pic() -> Img {
        // 4x2: luma 16..23, chroma (2x1) u = [100, 200], v = [50, 150].
        Img::Yuv(Yuv { w: 4, h: 2, y: (16..24).collect(), u: vec![100, 200], v: vec![50, 150] })
    }

    #[test]
    fn names_are_parsed_refused_or_unknown() {
        assert_eq!(OutPix::parse("nv12").unwrap(), OutPix::Nv12);
        assert_eq!(OutPix::parse("gray8").unwrap(), OutPix::Gray);
        // Known to FFmpeg, not written by Retina: unsupported (rc 69), never ignored.
        let e = OutPix::parse("yuv422p").unwrap_err();
        assert!(e.downcast_ref::<crate::ff::args::Unsupported>().is_some(), "{e:#}");
        // Unknown: FFmpeg's message.
        assert_eq!(OutPix::parse("yuv42p").unwrap_err().to_string(), "Unknown pixel format requested: yuv42p.");
    }

    #[test]
    fn ten_bit_output_needs_an_eight_bit_source() {
        assert!(OutPix::Yuv420p10le.check_depth(8).is_ok());
        assert!(OutPix::Yuv420p10le.check_depth(10).is_err());
        assert!(OutPix::Yuv420p.check_depth(10).is_ok());
    }

    #[test]
    fn layouts() {
        let b = bytes(&pic(), OutPix::Nv12, false, 1);
        assert_eq!(&b[8..], &[100, 50, 200, 150]);
        let b = bytes(&pic(), OutPix::Yuv420p10le, false, 1);
        assert_eq!(b.len(), 2 * 12);
        assert_eq!(&b[..4], &[64, 0, 68, 0]); // 16 << 2, 17 << 2
        let b = bytes(&pic(), OutPix::Yuv444p, false, 1);
        assert_eq!(b.len(), 3 * 8);
        // yuvj420p: 16 -> 0, 235 -> 255 (luma); 128 stays 128 (chroma).
        let full = Img::Yuv(Yuv { w: 2, h: 2, y: vec![16, 235, 16, 235], u: vec![128], v: vec![240] });
        let b = bytes(&full, OutPix::Yuvj420p, false, 1);
        assert_eq!(&b[..4], &[0, 255, 0, 255]);
        assert_eq!(b[4], 128);
        assert_eq!(b[5], 255);
    }
}
