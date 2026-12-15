//! H.264 on VA-API: progressive frames (Constrained Baseline, Main, High; 8-bit 4:2:0).
//! Interlaced streams (field pictures, MBAFF) are refused and decode on the CPU.
//!
//! The bitstream is parsed by cros-codecs (ChromeOS, BSD-3-Clause), whose DPB also does the
//! reference marking (sliding window, MMCO) and the initial reference lists. The decoding
//! process around it (picture order count, frame_num gaps, list modification) follows its
//! stateless decoder, ported here for frames only. Pictures are copied out as soon as they
//! are decoded: Retina's frame reader puts them in display order, so the DPB's output
//! ("bumping") process is only used to drop pictures it no longer needs.

use super::super::super::codec::{Decoder, StreamInfo};
use super::super::super::h264::Picture;
use super::va_sys as va;
use super::{bytes_of, Session, BUF_IQ_MATRIX, BUF_PICTURE, BUF_SLICE_DATA, BUF_SLICE_PARAM, INVALID};
use anyhow::{anyhow, bail, Context, Result};
use cros_codecs::codec::h264::dpb::{Dpb, DpbEntry};
use cros_codecs::codec::h264::parser::{MaxLongTermFrameIdx, Nalu, NaluType, Parser, Pps, SliceHeader, SliceType, Sps};
use cros_codecs::codec::h264::picture::{IsIdr, PictureData, Reference};
use std::io::Cursor;
use std::rc::Rc;

const PROFILE_MAIN: i32 = 6;
const PROFILE_HIGH: i32 = 7;
const PROFILE_CONSTRAINED_BASELINE: i32 = 13;
const PIC_INVALID: u32 = 1;
const PIC_SHORT_TERM: u32 = 8;
const PIC_LONG_TERM: u32 = 16;
/// DPB pictures (16 at most) plus the one being decoded, plus one.
const SURFACES: usize = 18;

/// The VA profile for this stream (`None`: not decodable here).
pub(super) fn profile(info: &StreamInfo) -> Option<i32> {
    if info.bit_depth != 8 || info.chroma != 1 {
        return None;
    }
    Some(match info.profile.as_str() {
        p if p.starts_with("Constrained Baseline") => PROFILE_CONSTRAINED_BASELINE,
        p if p.starts_with("Main") => PROFILE_MAIN,
        // VA-API has no plain Baseline (ASO/FMO); High also decodes Main and Baseline streams
        // without those tools, as FFmpeg does.
        _ => PROFILE_HIGH,
    })
}

/// What the previous (reference) picture leaves for the next picture order count.
#[derive(Default, Clone, Copy)]
struct Prev {
    frame_num: u32,
    frame_num_offset: u32,
    has_mmco_5: bool,
    top_field_order_cnt: i32,
    pic_order_cnt_msb: i32,
    pic_order_cnt_lsb: i32,
}

impl Prev {
    fn of(p: &PictureData) -> Prev {
        Prev {
            frame_num: p.frame_num,
            frame_num_offset: p.frame_num_offset,
            has_mmco_5: p.has_mmco_5,
            top_field_order_cnt: p.top_field_order_cnt,
            pic_order_cnt_msb: p.pic_order_cnt_msb,
            pic_order_cnt_lsb: p.pic_order_cnt_lsb,
        }
    }
}

/// The picture being decoded.
struct Current {
    pic: PictureData,
    surface: usize,
    pps: Rc<Pps>,
    lists: cros_codecs::codec::h264::dpb::ReferencePicLists,
    /// Parameter buffers of the picture, then one slice parameter and data pair per slice.
    bufs: Vec<(i32, Vec<u8>)>,
    tag: u64,
}

pub struct H264 {
    s: Session,
    parser: Parser,
    dpb: Dpb<usize>,
    prev_ref: Prev,
    prev: Prev,
    max_long_term_frame_idx: MaxLongTermFrameIdx,
    nal_len: usize,
    params: Vec<Vec<u8>>,
    buf: Vec<u8>,
    cur: Option<Current>,
}

impl H264 {
    pub(super) fn new(info: &StreamInfo, config: &[u8], node: Option<&str>, out: Option<(u32, u32)>) -> Result<H264> {
        let profile = profile(info).ok_or_else(|| anyhow!("H.264 {} is not decodable with VA-API here", info.pix_fmt()))?;
        let c = super::super::super::h264::parse_avcc(config)?;
        let mut dpb = Dpb::default();
        dpb.set_limits(16, 0);
        Ok(H264 {
            s: Session::new(profile, super::RT_FORMAT_YUV420, info.width.div_ceil(16) * 16, info.height.div_ceil(16) * 16, SURFACES, node, out)?
                .with_crop(info.width, info.height),
            parser: Parser::default(),
            dpb,
            prev_ref: Prev::default(),
            prev: Prev::default(),
            max_long_term_frame_idx: MaxLongTermFrameIdx::NoLongTermFrameIndices,
            nal_len: c.nal_len,
            params: c.sps.into_iter().chain(c.pps).collect(),
            buf: vec![],
            cur: None,
        })
    }

    fn apply_sps(&mut self, sps: &Sps) -> Result<()> {
        if !sps.frame_mbs_only_flag {
            bail!("interlaced H.264 is not wired up for VA-API");
        }
        let max_dpb = sps.max_dpb_frames().min(16);
        let order = sps.max_num_order_frames() as usize;
        self.dpb.set_limits(max_dpb, if order > max_dpb { 0 } else { order });
        self.dpb.set_interlaced(false);
        Ok(())
    }

    /// 8.2.1: TopFieldOrderCnt, BottomFieldOrderCnt and PicOrderCnt of a frame.
    fn order_count(&mut self, pic: &mut PictureData, sps: &Sps) -> Result<()> {
        let idr = matches!(pic.is_idr, IsIdr::Yes { .. });
        match pic.pic_order_cnt_type {
            0 => {
                let (prev_msb, prev_lsb) = if idr {
                    (0, 0)
                } else if self.prev_ref.has_mmco_5 {
                    (0, self.prev_ref.top_field_order_cnt)
                } else {
                    (self.prev_ref.pic_order_cnt_msb, self.prev_ref.pic_order_cnt_lsb)
                };
                let max_lsb = 1i32 << (sps.log2_max_pic_order_cnt_lsb_minus4 + 4);
                let lsb = pic.pic_order_cnt_lsb;
                pic.pic_order_cnt_msb = if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                    prev_msb + max_lsb
                } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                    prev_msb - max_lsb
                } else {
                    prev_msb
                };
                pic.top_field_order_cnt = pic.pic_order_cnt_msb + lsb;
                pic.bottom_field_order_cnt = pic.top_field_order_cnt + pic.delta_pic_order_cnt_bottom;
            }
            1 | 2 => {
                let prev_offset = if self.prev.has_mmco_5 { 0 } else { self.prev.frame_num_offset };
                pic.frame_num_offset = if idr {
                    0
                } else if self.prev.frame_num > pic.frame_num {
                    prev_offset + sps.max_frame_num()
                } else {
                    prev_offset
                };
                if pic.pic_order_cnt_type == 1 {
                    let cycle = sps.num_ref_frames_in_pic_order_cnt_cycle as u32;
                    let mut abs = if cycle != 0 { pic.frame_num_offset + pic.frame_num } else { 0 };
                    if pic.nal_ref_idc == 0 && abs > 0 {
                        abs -= 1;
                    }
                    let mut expected = 0i32;
                    if abs > 0 {
                        let cnt = (abs - 1) / cycle;
                        let in_cycle = (abs - 1) % cycle;
                        expected = cnt as i32 * sps.expected_delta_per_pic_order_cnt_cycle;
                        for i in 0..=in_cycle as usize {
                            expected += sps.offset_for_ref_frame[i];
                        }
                    }
                    if pic.nal_ref_idc == 0 {
                        expected += sps.offset_for_non_ref_pic;
                    }
                    pic.top_field_order_cnt = expected + pic.delta_pic_order_cnt0;
                    pic.bottom_field_order_cnt = pic.top_field_order_cnt + sps.offset_for_top_to_bottom_field + pic.delta_pic_order_cnt1;
                } else {
                    let poc = if idr {
                        0
                    } else if pic.nal_ref_idc == 0 {
                        2 * (pic.frame_num_offset + pic.frame_num) as i32 - 1
                    } else {
                        2 * (pic.frame_num_offset + pic.frame_num) as i32
                    };
                    pic.top_field_order_cnt = poc;
                    pic.bottom_field_order_cnt = poc;
                }
            }
            t => bail!("invalid pic_order_cnt_type {t}"),
        }
        pic.pic_order_cnt = pic.top_field_order_cnt.min(pic.bottom_field_order_cnt);
        Ok(())
    }

    /// 8.2.5.2: frames missing from frame_num (allowed by the SPS) become "non-existing"
    /// short-term references.
    fn frame_num_gap(&mut self, sps: &Sps, frame_num: u32) -> Result<()> {
        if self.dpb.is_empty() {
            return Ok(());
        }
        if !sps.gaps_in_frame_num_value_allowed_flag {
            // A stream that starts here after a cut, or lost pictures: carry on as FFmpeg does.
            return Ok(());
        }
        let max = sps.max_frame_num();
        let mut n = (self.prev_ref.frame_num + 1) % max;
        while n != frame_num {
            let mut pic = PictureData::new_non_existing(n, 0);
            self.order_count(&mut pic, sps)?;
            self.dpb.update_pic_nums(n, max, &pic);
            self.dpb.sliding_window_marking(&mut pic, sps);
            let _ = self.dpb.bump_as_needed(&pic);
            self.dpb.store_picture(pic.into_rc(), None).map_err(|e| anyhow!("{e}"))?;
            self.prev_ref = Prev { frame_num: n, ..self.prev_ref };
            n = (n + 1) % max;
        }
        Ok(())
    }

    fn free_surface(&self) -> Result<usize> {
        let used: Vec<usize> = self.dpb.entries().iter().filter_map(|e| e.reference.or(e.decoded_frame)).collect();
        (0..self.s.surfaces.len()).find(|i| !used.contains(i)).ok_or_else(|| anyhow!("H.264: no free surface"))
    }

    fn begin(&mut self, hdr: &SliceHeader, nalu_idr: bool, nal_ref_idc: u8, slice: &cros_codecs::codec::h264::parser::Slice, tag: u64) -> Result<()> {
        let pps = Rc::clone(self.parser.get_pps(hdr.pic_parameter_set_id).context("H.264: unknown PPS")?);
        let sps = pps.sps.clone();
        if hdr.field_pic_flag {
            bail!("H.264 field pictures are not wired up for VA-API");
        }
        let _ = nal_ref_idc;
        if nalu_idr {
            self.prev_ref.frame_num = 0;
        }
        let frame_num = hdr.frame_num as u32;
        if frame_num != self.prev_ref.frame_num && frame_num != (self.prev_ref.frame_num + 1) % sps.max_frame_num() {
            self.frame_num_gap(&sps, frame_num)?;
        }
        let mut pic = PictureData::new_from_slice(slice, &sps, 0, None);
        self.order_count(&mut pic, &sps)?;
        if matches!(pic.is_idr, IsIdr::Yes { .. }) {
            // Pictures are already out: an IDR starts with an empty DPB either way.
            self.dpb.clear();
        }
        self.dpb.update_pic_nums(frame_num, sps.max_frame_num(), &pic);
        let lists = self.dpb.build_ref_pic_lists(&pic);
        let surface = self.free_surface()?;
        let pp = self.pic_param(&pic, surface, &sps, &pps, hdr);
        let iq = iq_matrix(&pps);
        self.cur = Some(Current { pic, surface, pps, lists, bufs: vec![(BUF_PICTURE, bytes_of(&pp).to_vec()), (BUF_IQ_MATRIX, bytes_of(&iq).to_vec())], tag });
        Ok(())
    }

    fn va_pic(&self, p: &PictureData, surface: usize) -> va::VAPictureH264 {
        let mut flags = 0;
        let frame_idx = match p.reference() {
            Reference::LongTerm => {
                flags |= PIC_LONG_TERM;
                p.long_term_frame_idx
            }
            Reference::ShortTerm => {
                flags |= PIC_SHORT_TERM;
                p.frame_num
            }
            Reference::None => p.frame_num,
        };
        va::VAPictureH264 {
            picture_id: self.s.surfaces[surface],
            frame_idx,
            flags,
            TopFieldOrderCnt: p.top_field_order_cnt,
            BottomFieldOrderCnt: p.bottom_field_order_cnt,
            va_reserved: [0; 4],
        }
    }

    fn pic_param(&self, pic: &PictureData, surface: usize, sps: &Sps, pps: &Pps, hdr: &SliceHeader) -> va::VAPictureParameterBufferH264 {
        // SAFETY: plain C data.
        let mut p: va::VAPictureParameterBufferH264 = unsafe { std::mem::zeroed() };
        p.CurrPic = self.va_pic(pic, surface);
        p.CurrPic.flags &= !(PIC_SHORT_TERM | PIC_LONG_TERM);
        let invalid =
            va::VAPictureH264 { picture_id: INVALID, frame_idx: 0, flags: PIC_INVALID, TopFieldOrderCnt: 0, BottomFieldOrderCnt: 0, va_reserved: [0; 4] };
        p.ReferenceFrames = [invalid; 16];
        let refs = self.dpb.short_term_refs_iter().chain(self.dpb.long_term_refs_iter()).filter(|e| !e.pic.borrow().nonexisting);
        for (k, e) in refs.take(16).enumerate() {
            if let Some(s) = e.reference {
                p.ReferenceFrames[k] = self.va_pic(&e.pic.borrow(), s);
            }
        }
        p.picture_width_in_mbs_minus1 = sps.pic_width_in_mbs_minus1;
        p.picture_height_in_mbs_minus1 = sps.pic_height_in_map_units_minus1;
        p.bit_depth_luma_minus8 = sps.bit_depth_luma_minus8;
        p.bit_depth_chroma_minus8 = sps.bit_depth_chroma_minus8;
        p.num_ref_frames = sps.max_num_ref_frames;
        // SAFETY: plain C data.
        let mut seq: va::_VAPictureParameterBufferH264__bindgen_ty_1__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        seq.set_chroma_format_idc(sps.chroma_format_idc as u32);
        seq.set_residual_colour_transform_flag(sps.separate_colour_plane_flag as u32);
        seq.set_gaps_in_frame_num_value_allowed_flag(sps.gaps_in_frame_num_value_allowed_flag as u32);
        seq.set_frame_mbs_only_flag(sps.frame_mbs_only_flag as u32);
        seq.set_mb_adaptive_frame_field_flag(sps.mb_adaptive_frame_field_flag as u32);
        seq.set_direct_8x8_inference_flag(sps.direct_8x8_inference_flag as u32);
        // A.3.3.2: MinLumaBiPredSize8x8 from level 3.1 on.
        seq.set_MinLumaBiPredSize8x8((sps.level_idc as u8 >= 31) as u32);
        seq.set_log2_max_frame_num_minus4(sps.log2_max_frame_num_minus4 as u32);
        seq.set_pic_order_cnt_type(sps.pic_order_cnt_type as u32);
        seq.set_log2_max_pic_order_cnt_lsb_minus4(sps.log2_max_pic_order_cnt_lsb_minus4 as u32);
        seq.set_delta_pic_order_always_zero_flag(sps.delta_pic_order_always_zero_flag as u32);
        p.seq_fields.bits = seq;
        p.pic_init_qp_minus26 = pps.pic_init_qp_minus26;
        p.pic_init_qs_minus26 = pps.pic_init_qs_minus26;
        p.chroma_qp_index_offset = pps.chroma_qp_index_offset;
        p.second_chroma_qp_index_offset = pps.second_chroma_qp_index_offset;
        // SAFETY: plain C data.
        let mut pf: va::_VAPictureParameterBufferH264__bindgen_ty_2__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        pf.set_entropy_coding_mode_flag(pps.entropy_coding_mode_flag as u32);
        pf.set_weighted_pred_flag(pps.weighted_pred_flag as u32);
        pf.set_weighted_bipred_idc(pps.weighted_bipred_idc as u32);
        pf.set_transform_8x8_mode_flag(pps.transform_8x8_mode_flag as u32);
        pf.set_field_pic_flag(hdr.field_pic_flag as u32);
        pf.set_constrained_intra_pred_flag(pps.constrained_intra_pred_flag as u32);
        pf.set_pic_order_present_flag(pps.bottom_field_pic_order_in_frame_present_flag as u32);
        pf.set_deblocking_filter_control_present_flag(pps.deblocking_filter_control_present_flag as u32);
        pf.set_redundant_pic_cnt_present_flag(pps.redundant_pic_cnt_present_flag as u32);
        pf.set_reference_pic_flag((pic.nal_ref_idc != 0) as u32);
        p.pic_fields.bits = pf;
        p.frame_num = hdr.frame_num;
        p
    }

    /// 8.2.4.3: modification of a reference list (indices into the DPB).
    fn modify(&self, pic: &PictureData, hdr: &SliceHeader, l1: bool, init: &[usize]) -> Result<Vec<usize>> {
        let (flag, n_minus1, mods) = if l1 {
            (hdr.ref_pic_list_modification_flag_l1, hdr.num_ref_idx_l1_active_minus1, &hdr.ref_pic_list_modification_l1)
        } else {
            (hdr.ref_pic_list_modification_flag_l0, hdr.num_ref_idx_l0_active_minus1, &hdr.ref_pic_list_modification_l0)
        };
        let n = n_minus1 as usize + 1;
        let mut list: Vec<usize> = init.iter().copied().take(n).collect();
        if !flag {
            return Ok(list);
        }
        let entries = self.dpb.entries();
        let index_of = |e: &DpbEntry<usize>| entries.iter().position(|x| std::ptr::eq(x, e)).unwrap();
        let max_pic_num = hdr.max_pic_num as i32;
        let mut pred = pic.pic_num;
        let mut ref_idx = 0usize;
        for m in mods {
            let (target, is_long, num): (usize, bool, i32) = match m.modification_of_pic_nums_idc {
                0 | 1 => {
                    let abs = m.abs_diff_pic_num_minus1 as i32 + 1;
                    let no_wrap = if m.modification_of_pic_nums_idc == 0 {
                        if pred - abs < 0 {
                            pred - abs + max_pic_num
                        } else {
                            pred - abs
                        }
                    } else if pred + abs >= max_pic_num {
                        pred + abs - max_pic_num
                    } else {
                        pred + abs
                    };
                    pred = no_wrap;
                    let num = if no_wrap > pic.pic_num { no_wrap - max_pic_num } else { no_wrap };
                    let e = self.dpb.find_short_term_with_pic_num(num).ok_or_else(|| anyhow!("H.264: no short-term reference with pic_num {num}"))?;
                    (index_of(e), false, num)
                }
                2 => {
                    let num = m.long_term_pic_num;
                    let e = self
                        .dpb
                        .find_long_term_with_long_term_pic_num(num)
                        .ok_or_else(|| anyhow!("H.264: no long-term reference with long_term_pic_num {num}"))?;
                    (index_of(e), true, num as i32)
                }
                3 => break,
                x => bail!("H.264: modification_of_pic_nums_idc {x}"),
            };
            if ref_idx > list.len() {
                bail!("H.264: invalid reference list modification");
            }
            list.insert(ref_idx, target);
            ref_idx += 1;
            let mut keep = ref_idx;
            for c in ref_idx..list.len().min(n + 1) {
                let p = entries[list[c]].pic.borrow();
                let same = if is_long {
                    matches!(p.reference(), Reference::LongTerm) && p.long_term_pic_num as i32 == num
                } else {
                    matches!(p.reference(), Reference::ShortTerm) && p.pic_num == num
                };
                if !same {
                    list[keep] = list[c];
                    keep += 1;
                }
            }
            list.truncate(keep.max(ref_idx).min(list.len()));
            list.truncate(n);
        }
        Ok(list)
    }

    fn slice(&mut self, s: &cros_codecs::codec::h264::parser::Slice) -> Result<()> {
        let cur = self.cur.as_ref().unwrap();
        let hdr = &s.header;
        let pps = self.parser.get_pps(hdr.pic_parameter_set_id).context("H.264: unknown PPS")?;
        let sps = &pps.sps;
        let (l0, l1) = match hdr.slice_type {
            SliceType::P | SliceType::Sp => (self.modify(&cur.pic, hdr, false, &cur.lists.ref_pic_list_p0)?, vec![]),
            SliceType::B => (self.modify(&cur.pic, hdr, false, &cur.lists.ref_pic_list_b0)?, self.modify(&cur.pic, hdr, true, &cur.lists.ref_pic_list_b1)?),
            _ => (vec![], vec![]),
        };
        // SAFETY: plain C data.
        let mut sp: va::VASliceParameterBufferH264 = unsafe { std::mem::zeroed() };
        sp.slice_data_size = s.nalu.size as u32;
        sp.slice_data_bit_offset = hdr.header_bit_size as u16;
        sp.first_mb_in_slice = hdr.first_mb_in_slice as u16;
        sp.slice_type = hdr.slice_type as u8;
        sp.direct_spatial_mv_pred_flag = hdr.direct_spatial_mv_pred_flag as u8;
        sp.num_ref_idx_l0_active_minus1 = hdr.num_ref_idx_l0_active_minus1;
        sp.num_ref_idx_l1_active_minus1 = hdr.num_ref_idx_l1_active_minus1;
        sp.cabac_init_idc = hdr.cabac_init_idc;
        sp.slice_qp_delta = hdr.slice_qp_delta;
        sp.disable_deblocking_filter_idc = hdr.disable_deblocking_filter_idc;
        sp.slice_alpha_c0_offset_div2 = hdr.slice_alpha_c0_offset_div2;
        sp.slice_beta_offset_div2 = hdr.slice_beta_offset_div2;
        let invalid =
            va::VAPictureH264 { picture_id: INVALID, frame_idx: 0, flags: PIC_INVALID, TopFieldOrderCnt: 0, BottomFieldOrderCnt: 0, va_reserved: [0; 4] };
        sp.RefPicList0 = [invalid; 32];
        sp.RefPicList1 = [invalid; 32];
        let entries = self.dpb.entries();
        for (k, &i) in l0.iter().enumerate().take(32) {
            if let Some(s) = entries[i].reference {
                sp.RefPicList0[k] = self.va_pic(&entries[i].pic.borrow(), s);
            }
        }
        for (k, &i) in l1.iter().enumerate().take(32) {
            if let Some(s) = entries[i].reference {
                sp.RefPicList1[k] = self.va_pic(&entries[i].pic.borrow(), s);
            }
        }
        let w = &hdr.pred_weight_table;
        sp.luma_log2_weight_denom = w.luma_log2_weight_denom;
        sp.chroma_log2_weight_denom = w.chroma_log2_weight_denom;
        let (fill0, fill1) = if pps.weighted_pred_flag && (hdr.slice_type.is_p() || hdr.slice_type.is_sp()) {
            (true, false)
        } else if pps.weighted_bipred_idc == 1 && hdr.slice_type.is_b() {
            (true, true)
        } else {
            (false, false)
        };
        let chroma = sps.chroma_array_type() != 0;
        if fill0 {
            sp.luma_weight_l0_flag = 1;
            sp.chroma_weight_l0_flag = chroma as u8;
            for i in 0..=hdr.num_ref_idx_l0_active_minus1 as usize {
                sp.luma_weight_l0[i] = w.luma_weight_l0[i];
                sp.luma_offset_l0[i] = w.luma_offset_l0[i] as i16;
                for j in 0..2 {
                    sp.chroma_weight_l0[i][j] = w.chroma_weight_l0[i][j];
                    sp.chroma_offset_l0[i][j] = w.chroma_offset_l0[i][j] as i16;
                }
            }
        }
        if fill1 {
            sp.luma_weight_l1_flag = 1;
            sp.chroma_weight_l1_flag = chroma as u8;
            for i in 0..=hdr.num_ref_idx_l1_active_minus1 as usize {
                sp.luma_weight_l1[i] = w.luma_weight_l1[i];
                sp.luma_offset_l1[i] = w.luma_offset_l1[i];
                for j in 0..2 {
                    sp.chroma_weight_l1[i][j] = w.chroma_weight_l1[i][j];
                    sp.chroma_offset_l1[i][j] = w.chroma_offset_l1[i][j] as i16;
                }
            }
        }
        let data = s.nalu.as_ref().to_vec();
        let cur = self.cur.as_mut().unwrap();
        cur.bufs.push((BUF_SLICE_PARAM, bytes_of(&sp).to_vec()));
        cur.bufs.push((BUF_SLICE_DATA, data));
        Ok(())
    }

    /// Decode the picture, copy it out, and mark the references (8.2.5).
    fn finish(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let Some(cur) = self.cur.take() else { return Ok(()) };
        let target = self.s.surfaces[cur.surface];
        let bufs: Vec<(i32, &[u8])> = cur.bufs.iter().map(|(t, b)| (*t, b.as_slice())).collect();
        self.s.render(target, &bufs)?;
        self.s.emit(target, self.s.crop.0, self.s.crop.1, cur.tag, out)?;
        let sps = cur.pps.sps.clone();
        let mut pic = cur.pic;
        if pic.is_ref() {
            if matches!(pic.is_idr, IsIdr::Yes { .. }) {
                self.dpb.mark_all_as_unused_for_ref();
                if pic.ref_pic_marking.long_term_reference_flag {
                    pic.set_reference(Reference::LongTerm, false);
                    pic.long_term_frame_idx = 0;
                    self.max_long_term_frame_idx = MaxLongTermFrameIdx::Idx(0);
                } else {
                    pic.set_reference(Reference::ShortTerm, false);
                    self.max_long_term_frame_idx = MaxLongTermFrameIdx::NoLongTermFrameIndices;
                }
            } else if pic.ref_pic_marking.adaptive_ref_pic_marking_mode_flag {
                let marks = pic.ref_pic_marking.clone();
                for m in &marks.inner {
                    let r = match m.memory_management_control_operation {
                        0 => break,
                        1 => self.dpb.mmco_op_1(&pic, m),
                        2 => self.dpb.mmco_op_2(&pic, m),
                        3 => self.dpb.mmco_op_3(&pic, m),
                        4 => {
                            self.max_long_term_frame_idx = self.dpb.mmco_op_4(m);
                            Ok(())
                        }
                        5 => {
                            self.max_long_term_frame_idx = self.dpb.mmco_op_5(&mut pic);
                            Ok(())
                        }
                        6 => {
                            self.dpb.mmco_op_6(&mut pic, m);
                            Ok(())
                        }
                        x => bail!("H.264: unknown MMCO {x}"),
                    };
                    r.map_err(|e| anyhow!("H.264: {e}"))?;
                }
            } else {
                self.dpb.sliding_window_marking(&mut pic, &sps);
            }
            self.prev_ref = Prev::of(&pic);
        }
        self.prev = Prev::of(&pic);
        if pic.has_mmco_5 {
            self.dpb.clear();
        }
        let _ = self.dpb.bump_as_needed(&pic);
        if pic.is_ref() {
            // The picture is out already: in the DPB it only serves as a reference.
            self.dpb.store_picture(pic.into_rc(), Some(cur.surface)).map_err(|e| anyhow!("H.264: {e}"))?;
        }
        Ok(())
    }
}

/// Scaling lists in raster order, as `va.h` asks (the parser keeps the bitstream's zigzag order).
fn iq_matrix(pps: &Pps) -> va::VAIQMatrixBufferH264 {
    const Z4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
    const Z8: [usize; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36,
        29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
    ];
    // SAFETY: plain C data.
    let mut m: va::VAIQMatrixBufferH264 = unsafe { std::mem::zeroed() };
    for i in 0..6 {
        for k in 0..16 {
            m.ScalingList4x4[i][Z4[k]] = pps.scaling_lists_4x4[i][k];
        }
    }
    for i in 0..2 {
        for k in 0..64 {
            m.ScalingList8x8[i][Z8[k]] = pps.scaling_lists_8x8[i][k];
        }
    }
    m
}

impl Decoder for H264 {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let mut buf = std::mem::take(&mut self.buf);
        super::super::annexb(sample, self.nal_len, if first { &self.params } else { &[] }, &mut buf);
        let r = (|| -> Result<()> {
            let mut cursor = Cursor::new(buf.as_slice());
            while let Ok(nalu) = Nalu::next(&mut cursor) {
                match nalu.header.type_ {
                    NaluType::Sps => {
                        let sps = self.parser.parse_sps(&nalu).map_err(|e| anyhow!("H.264 SPS: {e}"))?.clone();
                        self.apply_sps(&sps)?;
                        let (w, h) = ((sps.pic_width_in_mbs_minus1 as u32 + 1) * 16, (sps.pic_height_in_map_units_minus1 as u32 + 1) * 16);
                        if (w, h) != (self.s.w, self.s.h) {
                            self.finish(out)?;
                            self.dpb.clear();
                            self.s.reshape(w, h)?;
                        }
                        // The picture handed out: the SPS's cropping (from the top left corner).
                        let v = sps.visible_rectangle();
                        if v.min.x == 0 && v.min.y == 0 {
                            self.s.crop = (v.max.x.min(w), v.max.y.min(h));
                        }
                    }
                    NaluType::Pps => {
                        self.parser.parse_pps(&nalu).map_err(|e| anyhow!("H.264 PPS: {e}"))?;
                    }
                    NaluType::Slice | NaluType::SliceIdr => {
                        let idr = nalu.header.idr_pic_flag;
                        let ref_idc = nalu.header.ref_idc;
                        let slice = self.parser.parse_slice_header(nalu).map_err(|e| anyhow!("H.264 slice: {e}"))?;
                        if self.cur.is_none() {
                            let hdr = slice.header.clone();
                            self.begin(&hdr, idr, ref_idc, &slice, tag)?;
                        }
                        self.slice(&slice)?;
                    }
                    _ => {}
                }
            }
            // A sample is an access unit: one picture.
            self.finish(out)
        })();
        self.buf = buf;
        if r.is_err() {
            self.cur = None;
        }
        r
    }
    fn flush(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        self.finish(out)
    }
    fn only(&mut self, tags: Option<std::collections::HashSet<u64>>) {
        self.s.only = tags;
    }
    fn high(&mut self, on: bool) {
        self.s.high_out = on;
    }
}
