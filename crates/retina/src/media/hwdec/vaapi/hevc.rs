//! HEVC on VA-API: Main and Main 10 (4:2:0).
//!
//! The bitstream is parsed by cros-codecs' parser (ChromeOS, BSD-3-Clause; vendored in
//! `h265_parser.rs` for one fix). The picture order count (8.3.1), the reference picture set (8.3.2) and the reference lists (8.3.4) are
//! derived here, following its stateless decoder; the VA parameters follow its VA-API backend.
//! Pictures are copied out as soon as they are decoded (Retina's frame reader orders them), so
//! the DPB only holds references.

use super::super::super::codec::{Decoder, StreamInfo};
use super::super::super::h264::Picture;
use super::cros::h265::{Nalu, NaluType, Parser, Pps, ShortTermRefPicSet, Slice, SliceHeader, Sps};
use super::va_sys as va;
use super::{bytes_of, Session, BUF_IQ_MATRIX, BUF_PICTURE, BUF_SLICE_DATA, BUF_SLICE_PARAM, INVALID};
use anyhow::{anyhow, bail, Context, Result};
use std::io::Cursor;
use std::rc::Rc;

const PIC_INVALID: u32 = 1;
const PIC_LONG_TERM: u32 = 8;
const RPS_ST_CURR_BEFORE: u32 = 16;
const RPS_ST_CURR_AFTER: u32 = 32;
const RPS_LT_CURR: u32 = 64;
/// 16 references, the picture being decoded, one spare.
const SURFACES: usize = 18;

/// What 8.3.1 needs of a picture (the previous TemporalId 0 one in particular).
#[derive(Clone, Copy)]
struct PictureData {
    slice_pic_order_cnt_lsb: i32,
    pic_order_cnt_msb: i32,
    pic_order_cnt_val: i32,
    no_rasl_output_flag: bool,
    valid_for_prev_tid0_pic: bool,
}

impl PictureData {
    /// 8.3.1, as cros-codecs' `PictureData::new_from_slice` does it.
    fn new_from_slice(slice: &Slice, first_in_stream: bool, prev_tid0: Option<&PictureData>, max_lsb: i32) -> PictureData {
        let ty = slice.nalu.header.type_;
        let lsb = slice.header.pic_order_cnt_lsb as i32;
        let no_rasl_output_flag = ty.is_idr() || ty.is_bla() || (ty.is_cra() && first_in_stream);
        let mut msb = 0;
        if !(ty.is_irap() && no_rasl_output_flag) {
            if let Some(p) = prev_tid0 {
                let (pl, pm) = (p.slice_pic_order_cnt_lsb, p.pic_order_cnt_msb);
                msb = if lsb < pl && pl - lsb >= max_lsb / 2 {
                    pm + max_lsb
                } else if lsb > pl && lsb - pl > max_lsb / 2 {
                    pm - max_lsb
                } else {
                    pm
                };
            }
        }
        PictureData {
            slice_pic_order_cnt_lsb: lsb,
            pic_order_cnt_msb: msb,
            pic_order_cnt_val: msb + lsb,
            no_rasl_output_flag,
            valid_for_prev_tid0_pic: slice.nalu.header.nuh_temporal_id() == 0 && !ty.is_radl() && !ty.is_rasl() && !ty.is_slnr(),
        }
    }
}

struct Ref {
    poc: i32,
    long_term: bool,
    surface: usize,
}

/// One slice segment waiting for the end of its picture (the last one is flagged).
struct PendingSlice {
    param: va::VASliceParameterBufferHEVC,
    data: Vec<u8>,
}

struct Current {
    surface: usize,
    poc: i32,
    /// ReferenceFrames of the picture parameters, by POC.
    refs: Vec<(i32, u32, usize)>,
    pic_param: Vec<u8>,
    iq: Option<Vec<u8>>,
    slices: Vec<PendingSlice>,
    /// The RPS sets of the picture (POCs), for the lists of its slices.
    st_before: Vec<i32>,
    st_after: Vec<i32>,
    lt_curr: Vec<i32>,
    tag: u64,
    /// pic_output_flag.
    output: bool,
}

pub struct Hevc {
    s: Session,
    parser: Parser,
    dpb: Vec<Ref>,
    prev_tid0: Option<PictureData>,
    first: bool,
    skip_rasl: bool,
    nal_len: usize,
    params: Vec<Vec<u8>>,
    buf: Vec<u8>,
    cur: Option<Current>,
}

impl Hevc {
    pub(super) fn new(info: &StreamInfo, config: &[u8], node: Option<&str>, out: Option<(u32, u32)>) -> Result<Hevc> {
        let (profile, rt) = super::profile_of(super::super::super::codec::Codec::Hevc, info)?;
        let c = super::super::super::hevc::parse_hvcc(config).unwrap_or(super::super::super::hevc::HvcConfig { nal_len: info.nal_len, nals: vec![] });
        Ok(Hevc {
            // The context is the coded size (radeonsi decodes to the context's size): HEVC codes
            // multiples of the minimum coding block, 8.
            s: Session::new(profile, rt, info.width.div_ceil(8) * 8, info.height.div_ceil(8) * 8, SURFACES, node, out)?.with_crop(info.width, info.height),
            parser: Parser::default(),
            dpb: vec![],
            prev_tid0: None,
            first: true,
            skip_rasl: false,
            nal_len: c.nal_len,
            params: c.nals,
            buf: vec![],
            cur: None,
        })
    }

    fn free_surface(&self) -> Result<usize> {
        (0..self.s.surfaces.len()).find(|i| !self.dpb.iter().any(|r| r.surface == *i)).ok_or_else(|| anyhow!("HEVC: no free surface"))
    }

    fn st_rps<'a>(hdr: &'a SliceHeader, sps: &'a Sps) -> &'a ShortTermRefPicSet {
        if hdr.curr_rps_idx == sps.num_short_term_ref_pic_sets {
            &hdr.short_term_ref_pic_set
        } else {
            &sps.short_term_ref_pic_set[hdr.curr_rps_idx as usize]
        }
    }

    /// Start a picture: POC, RPS (8.3.2), marking, the picture parameters.
    fn begin(&mut self, slice: &Slice, tag: u64) -> Result<bool> {
        let hdr = &slice.header;
        let ty = slice.nalu.header.type_;
        let pps = Rc::clone(self.parser.get_pps(hdr.pic_parameter_set_id).context("HEVC: unknown PPS")?);
        let sps = Rc::clone(&pps.sps);
        let max_lsb = 1i32 << (sps.log2_max_pic_order_cnt_lsb_minus4 + 4);
        let pic = PictureData::new_from_slice(slice, self.first, self.prev_tid0.as_ref(), max_lsb);
        if ty.is_irap() {
            self.skip_rasl = pic.no_rasl_output_flag && !ty.is_idr();
        } else if ty.is_rasl() && self.skip_rasl {
            // Leading pictures of the random access point decoding started at: they need
            // pictures from before it.
            return Ok(false);
        }
        self.first = false;
        if pic.valid_for_prev_tid0_pic {
            self.prev_tid0 = Some(pic);
        }
        let poc = pic.pic_order_cnt_val;
        if ty.is_irap() && pic.no_rasl_output_flag {
            self.dpb.clear();
        }
        let (mut st_before, mut st_after, mut st_foll, mut lt_curr, mut lt_foll) = (vec![], vec![], vec![], vec![], vec![]);
        if !ty.is_idr() {
            let rps = Self::st_rps(hdr, &sps);
            for i in 0..rps.num_negative_pics as usize {
                let p = poc + rps.delta_poc_s0[i];
                if rps.used_by_curr_pic_s0[i] {
                    st_before.push(p)
                } else {
                    st_foll.push(p)
                }
            }
            for i in 0..rps.num_positive_pics as usize {
                let p = poc + rps.delta_poc_s1[i];
                if rps.used_by_curr_pic_s1[i] {
                    st_after.push(p)
                } else {
                    st_foll.push(p)
                }
            }
            for i in 0..(hdr.num_long_term_sps + hdr.num_long_term_pics) as usize {
                let mut p = hdr.poc_lsb_lt[i] as i32;
                let msb = hdr.delta_poc_msb_present_flag[i];
                if msb {
                    p += poc - hdr.delta_poc_msb_cycle_lt[i] as i32 * max_lsb - (poc & (max_lsb - 1));
                }
                if hdr.used_by_curr_pic_lt[i] {
                    lt_curr.push((p, msb))
                } else {
                    lt_foll.push((p, msb))
                }
            }
        }
        // Marking: long-term first (they are found among all references), then short-term;
        // every other picture is no longer a reference.
        let mut keep = vec![false; self.dpb.len()];
        for &(p, msb) in lt_curr.iter().chain(&lt_foll) {
            let found = self.dpb.iter().position(|r| if msb { r.poc == p } else { r.poc & (max_lsb - 1) == p });
            if let Some(i) = found {
                self.dpb[i].long_term = true;
                keep[i] = true;
            }
        }
        for p in st_before.iter().chain(&st_after).chain(&st_foll) {
            if let Some(i) = self.dpb.iter().position(|r| !r.long_term && r.poc == *p) {
                keep[i] = true;
            }
        }
        let mut k = 0;
        self.dpb.retain(|_| {
            k += 1;
            keep[k - 1]
        });
        // The sets of the current picture, as POCs of pictures in the DPB.
        let lt_poc =
            |(p, msb): &(i32, bool)| self.dpb.iter().find(|r| r.long_term && if *msb { r.poc == *p } else { r.poc & (max_lsb - 1) == *p }).map(|r| r.poc);
        let lt_curr: Vec<i32> = lt_curr.iter().filter_map(lt_poc).collect();
        for p in st_before.iter().chain(&st_after) {
            if !self.dpb.iter().any(|r| r.poc == *p) {
                bail!("HEVC: reference POC {p} is missing");
            }
        }
        let surface = self.free_surface()?;
        let flag = |r: &Ref| -> u32 {
            let mut f = if r.long_term { PIC_LONG_TERM } else { 0 };
            if !r.long_term && st_before.contains(&r.poc) {
                f |= RPS_ST_CURR_BEFORE;
            } else if !r.long_term && st_after.contains(&r.poc) {
                f |= RPS_ST_CURR_AFTER;
            } else if r.long_term && lt_curr.contains(&r.poc) {
                f |= RPS_LT_CURR;
            }
            f
        };
        let refs: Vec<(i32, u32, usize)> = self.dpb.iter().take(15).map(|r| (r.poc, flag(r), r.surface)).collect();
        let pp = self.pic_param(&pic, ty, surface, &refs, &sps, &pps, hdr);
        let iq = sps.scaling_list_enabled_flag.then(|| bytes_of(&iq_matrix(&sps, &pps)).to_vec());
        let output = hdr.pic_output_flag;
        self.cur = Some(Current { surface, poc, refs, pic_param: bytes_of(&pp).to_vec(), iq, slices: vec![], st_before, st_after, lt_curr, tag, output });
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn pic_param(
        &self,
        pic: &PictureData,
        ty: NaluType,
        surface: usize,
        refs: &[(i32, u32, usize)],
        sps: &Sps,
        pps: &Pps,
        hdr: &SliceHeader,
    ) -> va::VAPictureParameterBufferHEVC {
        // SAFETY: plain C data.
        let mut p: va::VAPictureParameterBufferHEVC = unsafe { std::mem::zeroed() };
        p.CurrPic = va::VAPictureHEVC { picture_id: self.s.surfaces[surface], pic_order_cnt: pic.pic_order_cnt_val, flags: 0, va_reserved: [0; 4] };
        p.ReferenceFrames = [va::VAPictureHEVC { picture_id: INVALID, pic_order_cnt: 0, flags: PIC_INVALID, va_reserved: [0; 4] }; 15];
        for (k, &(poc, flags, s)) in refs.iter().enumerate() {
            p.ReferenceFrames[k] = va::VAPictureHEVC { picture_id: self.s.surfaces[s], pic_order_cnt: poc, flags, va_reserved: [0; 4] };
        }
        p.pic_width_in_luma_samples = sps.pic_width_in_luma_samples;
        p.pic_height_in_luma_samples = sps.pic_height_in_luma_samples;
        // SAFETY: plain C data.
        let mut f: va::_VAPictureParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        f.set_chroma_format_idc(sps.chroma_format_idc as u32);
        f.set_separate_colour_plane_flag(sps.separate_colour_plane_flag as u32);
        f.set_pcm_enabled_flag(sps.pcm_enabled_flag as u32);
        f.set_scaling_list_enabled_flag(sps.scaling_list_enabled_flag as u32);
        f.set_transform_skip_enabled_flag(pps.transform_skip_enabled_flag as u32);
        f.set_amp_enabled_flag(sps.amp_enabled_flag as u32);
        f.set_strong_intra_smoothing_enabled_flag(sps.strong_intra_smoothing_enabled_flag as u32);
        f.set_sign_data_hiding_enabled_flag(pps.sign_data_hiding_enabled_flag as u32);
        f.set_constrained_intra_pred_flag(pps.constrained_intra_pred_flag as u32);
        f.set_cu_qp_delta_enabled_flag(pps.cu_qp_delta_enabled_flag as u32);
        f.set_weighted_pred_flag(pps.weighted_pred_flag as u32);
        f.set_weighted_bipred_flag(pps.weighted_bipred_flag as u32);
        f.set_transquant_bypass_enabled_flag(pps.transquant_bypass_enabled_flag as u32);
        f.set_tiles_enabled_flag(pps.tiles_enabled_flag as u32);
        f.set_entropy_coding_sync_enabled_flag(pps.entropy_coding_sync_enabled_flag as u32);
        f.set_pps_loop_filter_across_slices_enabled_flag(pps.loop_filter_across_slices_enabled_flag as u32);
        f.set_loop_filter_across_tiles_enabled_flag(pps.loop_filter_across_tiles_enabled_flag as u32);
        f.set_pcm_loop_filter_disabled_flag(sps.pcm_loop_filter_disabled_flag as u32);
        p.pic_fields.bits = f;
        p.sps_max_dec_pic_buffering_minus1 = sps.max_dec_pic_buffering_minus1[sps.max_sub_layers_minus1 as usize];
        p.bit_depth_luma_minus8 = sps.bit_depth_luma_minus8;
        p.bit_depth_chroma_minus8 = sps.bit_depth_chroma_minus8;
        p.pcm_sample_bit_depth_luma_minus1 = sps.pcm_sample_bit_depth_luma_minus1;
        p.pcm_sample_bit_depth_chroma_minus1 = sps.pcm_sample_bit_depth_chroma_minus1;
        p.log2_min_luma_coding_block_size_minus3 = sps.log2_min_luma_coding_block_size_minus3;
        p.log2_diff_max_min_luma_coding_block_size = sps.log2_diff_max_min_luma_coding_block_size;
        p.log2_min_transform_block_size_minus2 = sps.log2_min_luma_transform_block_size_minus2;
        p.log2_diff_max_min_transform_block_size = sps.log2_diff_max_min_luma_transform_block_size;
        p.log2_min_pcm_luma_coding_block_size_minus3 = sps.log2_min_pcm_luma_coding_block_size_minus3;
        p.log2_diff_max_min_pcm_luma_coding_block_size = sps.log2_diff_max_min_pcm_luma_coding_block_size;
        p.max_transform_hierarchy_depth_intra = sps.max_transform_hierarchy_depth_intra;
        p.max_transform_hierarchy_depth_inter = sps.max_transform_hierarchy_depth_inter;
        p.init_qp_minus26 = pps.init_qp_minus26;
        p.diff_cu_qp_delta_depth = pps.diff_cu_qp_delta_depth;
        p.pps_cb_qp_offset = pps.cb_qp_offset;
        p.pps_cr_qp_offset = pps.cr_qp_offset;
        p.log2_parallel_merge_level_minus2 = pps.log2_parallel_merge_level_minus2;
        p.num_tile_columns_minus1 = pps.num_tile_columns_minus1;
        p.num_tile_rows_minus1 = pps.num_tile_rows_minus1;
        for (d, s) in p.column_width_minus1.iter_mut().zip(pps.column_width_minus1.iter()) {
            *d = *s as u16;
        }
        for (d, s) in p.row_height_minus1.iter_mut().zip(pps.row_height_minus1.iter()) {
            *d = *s as u16;
        }
        // SAFETY: plain C data.
        let mut sf: va::_VAPictureParameterBufferHEVC__bindgen_ty_2__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        sf.set_lists_modification_present_flag(pps.lists_modification_present_flag as u32);
        sf.set_long_term_ref_pics_present_flag(sps.long_term_ref_pics_present_flag as u32);
        sf.set_sps_temporal_mvp_enabled_flag(sps.temporal_mvp_enabled_flag as u32);
        sf.set_cabac_init_present_flag(pps.cabac_init_present_flag as u32);
        sf.set_output_flag_present_flag(pps.output_flag_present_flag as u32);
        sf.set_dependent_slice_segments_enabled_flag(pps.dependent_slice_segments_enabled_flag as u32);
        sf.set_pps_slice_chroma_qp_offsets_present_flag(pps.slice_chroma_qp_offsets_present_flag as u32);
        sf.set_sample_adaptive_offset_enabled_flag(sps.sample_adaptive_offset_enabled_flag as u32);
        sf.set_deblocking_filter_override_enabled_flag(pps.deblocking_filter_override_enabled_flag as u32);
        sf.set_pps_disable_deblocking_filter_flag(pps.deblocking_filter_disabled_flag as u32);
        sf.set_slice_segment_header_extension_present_flag(pps.slice_segment_header_extension_present_flag as u32);
        sf.set_RapPicFlag((ty as u32 >= NaluType::BlaWLp as u32 && ty as u32 <= NaluType::CraNut as u32) as u32);
        sf.set_IdrPicFlag(ty.is_idr() as u32);
        sf.set_IntraPicFlag(ty.is_irap() as u32);
        p.slice_parsing_fields.bits = sf;
        p.log2_max_pic_order_cnt_lsb_minus4 = sps.log2_max_pic_order_cnt_lsb_minus4;
        p.num_short_term_ref_pic_sets = sps.num_short_term_ref_pic_sets;
        p.num_long_term_ref_pic_sps = sps.num_long_term_ref_pics_sps;
        p.num_ref_idx_l0_default_active_minus1 = pps.num_ref_idx_l0_default_active_minus1;
        p.num_ref_idx_l1_default_active_minus1 = pps.num_ref_idx_l1_default_active_minus1;
        p.pps_beta_offset_div2 = pps.beta_offset_div2;
        p.pps_tc_offset_div2 = pps.tc_offset_div2;
        p.num_extra_slice_header_bits = pps.num_extra_slice_header_bits;
        p.st_rps_bits = hdr.st_rps_bits;
        p
    }

    /// One slice segment: its reference lists (8.3.4) as indices into ReferenceFrames.
    fn slice(&mut self, slice: &Slice) -> Result<()> {
        let pps = Rc::clone(self.parser.get_pps(slice.header.pic_parameter_set_id).context("HEVC: unknown PPS")?);
        let sps = &pps.sps;
        let cur = self.cur.as_mut().unwrap();
        let hdr = &slice.header;
        let index = |poc: i32| -> u8 { cur.refs.iter().position(|r| r.0 == poc).map(|i| i as u8).unwrap_or(0xff) };
        let mut lists = [[0xffu8; 15]; 2];
        if hdr.type_.is_p() || hdr.type_.is_b() {
            let rplm = &hdr.ref_pic_list_modification;
            for (l, first, second) in [(0, &cur.st_before, &cur.st_after), (1, &cur.st_after, &cur.st_before)] {
                if l == 1 && !hdr.type_.is_b() {
                    break;
                }
                let active = if l == 0 { hdr.num_ref_idx_l0_active_minus1 } else { hdr.num_ref_idx_l1_active_minus1 } as usize + 1;
                let n = active.max(hdr.num_pic_total_curr as usize);
                let mut temp: Vec<i32> = vec![];
                let total = first.len() + second.len() + cur.lt_curr.len();
                if total == 0 {
                    bail!("HEVC: an inter slice without references");
                }
                while temp.len() < n {
                    for p in first.iter().chain(second.iter()).chain(cur.lt_curr.iter()) {
                        if temp.len() < n {
                            temp.push(*p);
                        }
                    }
                }
                let (modified, entries) = if l == 0 {
                    (rplm.ref_pic_list_modification_flag_l0, &rplm.list_entry_l0[..])
                } else {
                    (rplm.ref_pic_list_modification_flag_l1, &rplm.list_entry_l1[..])
                };
                for i in 0..active.min(15) {
                    let poc = if modified { temp[entries[i] as usize] } else { temp[i] };
                    lists[l][i] = index(poc);
                }
            }
        }
        // SAFETY: plain C data.
        let mut p: va::VASliceParameterBufferHEVC = unsafe { std::mem::zeroed() };
        p.slice_data_size = slice.nalu.size as u32;
        p.slice_data_byte_offset = hdr.header_bit_size / 8;
        p.slice_segment_address = hdr.segment_address;
        p.RefPicList = lists;
        // SAFETY: plain C data.
        let mut fl: va::_VASliceParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        fl.set_dependent_slice_segment_flag(hdr.dependent_slice_segment_flag as u32);
        fl.set_slice_type(hdr.type_ as u32);
        fl.set_color_plane_id(hdr.colour_plane_id as u32);
        fl.set_slice_sao_luma_flag(hdr.sao_luma_flag as u32);
        fl.set_slice_sao_chroma_flag(hdr.sao_chroma_flag as u32);
        fl.set_mvd_l1_zero_flag(hdr.mvd_l1_zero_flag as u32);
        fl.set_cabac_init_flag(hdr.cabac_init_flag as u32);
        fl.set_slice_temporal_mvp_enabled_flag(hdr.temporal_mvp_enabled_flag as u32);
        fl.set_slice_deblocking_filter_disabled_flag(hdr.deblocking_filter_disabled_flag as u32);
        fl.set_collocated_from_l0_flag(hdr.collocated_from_l0_flag as u32);
        fl.set_slice_loop_filter_across_slices_enabled_flag(hdr.loop_filter_across_slices_enabled_flag as u32);
        p.LongSliceFlags.fields = fl;
        p.collocated_ref_idx = if hdr.temporal_mvp_enabled_flag { hdr.collocated_ref_idx } else { 0xff };
        p.num_ref_idx_l0_active_minus1 = hdr.num_ref_idx_l0_active_minus1;
        p.num_ref_idx_l1_active_minus1 = hdr.num_ref_idx_l1_active_minus1;
        p.slice_qp_delta = hdr.qp_delta;
        p.slice_cb_qp_offset = hdr.cb_qp_offset;
        p.slice_cr_qp_offset = hdr.cr_qp_offset;
        p.slice_beta_offset_div2 = hdr.beta_offset_div2;
        p.slice_tc_offset_div2 = hdr.tc_offset_div2;
        let w = &hdr.pred_weight_table;
        p.luma_log2_weight_denom = w.luma_log2_weight_denom;
        p.delta_chroma_log2_weight_denom = w.delta_chroma_log2_weight_denom;
        let half = sps.wp_offset_half_range_c as i32;
        let chroma_offset = |delta_w: i8, delta_o: i16| -> i8 {
            let cw = (1 << w.chroma_log2_weight_denom) + delta_w as i32;
            (half + delta_o as i32 - ((half * cw) >> w.chroma_log2_weight_denom)).clamp(-half, half - 1) as i8
        };
        for i in 0..15 {
            p.delta_luma_weight_l0[i] = w.delta_luma_weight_l0[i];
            p.luma_offset_l0[i] = w.luma_offset_l0[i];
            if hdr.type_.is_b() {
                p.delta_luma_weight_l1[i] = w.delta_luma_weight_l1[i];
                p.luma_offset_l1[i] = w.luma_offset_l1[i];
            }
            for j in 0..2 {
                p.delta_chroma_weight_l0[i][j] = w.delta_chroma_weight_l0[i][j];
                p.ChromaOffsetL0[i][j] = chroma_offset(w.delta_chroma_weight_l0[i][j], w.delta_chroma_offset_l0[i][j]);
                if hdr.type_.is_b() {
                    p.delta_chroma_weight_l1[i][j] = w.delta_chroma_weight_l1[i][j];
                    p.ChromaOffsetL1[i][j] = chroma_offset(w.delta_chroma_weight_l1[i][j], w.delta_chroma_offset_l1[i][j]);
                }
            }
        }
        p.five_minus_max_num_merge_cand = hdr.five_minus_max_num_merge_cand;
        p.num_entry_point_offsets = hdr.num_entry_point_offsets as u16;
        p.slice_data_num_emu_prevn_bytes = hdr.n_emulation_prevention_bytes as u16;
        cur.slices.push(PendingSlice { param: p, data: slice.nalu.as_ref().to_vec() });
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let Some(mut cur) = self.cur.take() else { return Ok(()) };
        if let Some(last) = cur.slices.last_mut() {
            // SAFETY: the union's bits view of a zeroed u32.
            let mut f = unsafe { last.param.LongSliceFlags.fields };
            f.set_LastSliceOfPic(1);
            last.param.LongSliceFlags.fields = f;
        }
        let params: Vec<Vec<u8>> = cur.slices.iter().map(|s| bytes_of(&s.param).to_vec()).collect();
        let mut bufs: Vec<(i32, &[u8])> = vec![(BUF_PICTURE, &cur.pic_param)];
        if let Some(iq) = &cur.iq {
            bufs.push((BUF_IQ_MATRIX, iq));
        }
        for (s, p) in cur.slices.iter().zip(&params) {
            bufs.push((BUF_SLICE_PARAM, p));
            bufs.push((BUF_SLICE_DATA, &s.data));
        }
        let target = self.s.surfaces[cur.surface];
        self.s.render(target, &bufs)?;
        if cur.output {
            self.s.emit(target, self.s.crop.0, self.s.crop.1, cur.tag, out)?;
        }
        // Every picture may be referenced by later ones (a sub-layer non-reference picture by
        // higher sub-layers): the next picture's RPS drops what is not.
        self.dpb.push(Ref { poc: cur.poc, long_term: false, surface: cur.surface });
        Ok(())
    }
}

/// Scaling lists in raster order (the parser keeps the up-right diagonal order).
fn iq_matrix(sps: &Sps, pps: &Pps) -> va::VAIQMatrixBufferHEVC {
    const fn diagonal<const N: usize, const R: usize>() -> [usize; N] {
        let (mut i, mut x, mut y) = (0usize, 0i32, 0i32);
        let mut out = [0; N];
        loop {
            while y >= 0 {
                if x < R as i32 && y < R as i32 {
                    out[i] = (x + R as i32 * y) as usize;
                    i += 1;
                }
                y -= 1;
                x += 1;
            }
            y = x;
            x = 0;
            if i >= N {
                break;
            }
        }
        out
    }
    const D4: [usize; 16] = diagonal::<16, 4>();
    const D8: [usize; 64] = diagonal::<64, 8>();
    let l = if pps.scaling_list_data_present_flag || !sps.scaling_list_data_present_flag { &pps.scaling_list } else { &sps.scaling_list };
    // SAFETY: plain C data.
    let mut m: va::VAIQMatrixBufferHEVC = unsafe { std::mem::zeroed() };
    for i in 0..6 {
        for k in 0..16 {
            m.ScalingList4x4[i][D4[k]] = l.scaling_list_4x4[i][k];
        }
        for k in 0..64 {
            m.ScalingList8x8[i][D8[k]] = l.scaling_list_8x8[i][k];
            m.ScalingList16x16[i][D8[k]] = l.scaling_list_16x16[i][k];
        }
        m.ScalingListDC16x16[i] = (l.scaling_list_dc_coef_minus8_16x16[i] + 8) as u8;
    }
    for (j, i) in [0usize, 3].into_iter().enumerate() {
        for k in 0..64 {
            m.ScalingList32x32[j][D8[k]] = l.scaling_list_32x32[i][k];
        }
        m.ScalingListDC32x32[j] = (l.scaling_list_dc_coef_minus8_32x32[i] + 8) as u8;
    }
    m
}

impl Decoder for Hevc {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let mut buf = std::mem::take(&mut self.buf);
        super::super::annexb(sample, self.nal_len, if first { &self.params } else { &[] }, &mut buf);
        let r = (|| -> Result<()> {
            let mut cursor = Cursor::new(buf.as_slice());
            let mut skipping = false;
            while let Ok(nalu) = Nalu::next(&mut cursor) {
                let ty = nalu.header.type_;
                match ty {
                    NaluType::VpsNut => {
                        self.parser.parse_vps(&nalu).map_err(|e| anyhow!("HEVC VPS: {e}"))?;
                    }
                    NaluType::SpsNut => {
                        let sps = self.parser.parse_sps(&nalu).map_err(|e| anyhow!("HEVC SPS: {e}"))?;
                        let (w, h) = (sps.pic_width_in_luma_samples as u32, sps.pic_height_in_luma_samples as u32);
                        // The picture handed out: the conformance window (from the top left corner).
                        let v = sps.visible_rectangle();
                        let crop = (v.min.x == 0 && v.min.y == 0).then(|| (v.max.x.min(w), v.max.y.min(h)));
                        if (w, h) != (self.s.w, self.s.h) {
                            self.finish(out)?;
                            self.dpb.clear();
                            self.s.reshape(w, h)?;
                        }
                        if let Some(c) = crop {
                            self.s.crop = c;
                        }
                    }
                    NaluType::PpsNut => {
                        self.parser.parse_pps(&nalu).map_err(|e| anyhow!("HEVC PPS: {e}"))?;
                    }
                    t if (t as u8) < 32 => {
                        let slice = self.parser.parse_slice_header(nalu).map_err(|e| anyhow!("HEVC slice: {e}"))?;
                        if slice.header.first_slice_segment_in_pic_flag {
                            self.finish(out)?;
                            skipping = !self.begin(&slice, tag)?;
                        }
                        if !skipping && self.cur.is_some() {
                            self.slice(&slice)?;
                        }
                    }
                    _ => {}
                }
            }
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
