//! AV1 on VA-API: profile 0 (8 and 10-bit 4:2:0).
//!
//! cros-codecs' parser (ChromeOS, BSD-3-Clause) reads the OBUs and keeps the reference state
//! the frame headers depend on; the VA parameters follow its VA-API backend. Film grain is not
//! wired up: a sequence that may carry it is refused (and decodes on the CPU, which applies
//! it exactly).

use super::super::super::codec::{Decoder, StreamInfo};
use super::super::super::h264::Picture;
use super::cros::av1::{BitDepth, FrameHeaderObu, ObuAction, ParsedObu, Parser, SequenceHeaderObu, TileGroupObu, WarpModelType};
use super::va_sys as va;
use super::{bytes_of, Session, BUF_PICTURE, BUF_SLICE_DATA, BUF_SLICE_PARAM, INVALID};
use anyhow::{anyhow, bail, Result};
use std::rc::Rc;

/// 8 reference slots, the frame being decoded, one spare.
const SURFACES: usize = 10;

struct Current {
    hdr: FrameHeaderObu,
    surface: usize,
    pic: Vec<u8>,
    /// Per tile group: the slice parameter array and the OBU data.
    groups: Vec<(Vec<u8>, usize, Vec<u8>)>,
}

pub struct Av1 {
    s: Session,
    parser: Parser,
    seq: Option<Rc<SequenceHeaderObu>>,
    /// Surface index held by each of the 8 reference slots.
    slots: [Option<usize>; 8],
    config_obus: Vec<u8>,
    cur: Option<Current>,
}

impl Av1 {
    pub(super) fn new(info: &StreamInfo, config: &[u8], node: Option<&str>, out: Option<(u32, u32)>) -> Result<Av1> {
        let (profile, rt) = super::profile_of(super::super::super::codec::Codec::Av1, info)?;
        Ok(Av1 {
            s: Session::new(profile, rt, info.width, info.height, SURFACES, node, out)?.with_crop(info.width, info.height),
            parser: Parser::default(),
            seq: None,
            slots: [None; 8],
            config_obus: config.get(4..).unwrap_or(&[]).to_vec(),
            cur: None,
        })
    }

    fn free_surface(&self) -> Result<usize> {
        (0..self.s.surfaces.len()).find(|i| !self.slots.contains(&Some(*i))).ok_or_else(|| anyhow!("AV1: no free surface"))
    }

    fn sequence(&mut self, seq: Rc<SequenceHeaderObu>) -> Result<()> {
        if seq.film_grain_params_present {
            bail!("AV1 film grain is not wired up for VA-API");
        }
        if seq.seq_profile as u32 != 0 {
            bail!("AV1 profile {} is not wired up for VA-API", seq.seq_profile as u32);
        }
        let (w, h) = (seq.max_frame_width_minus_1 as u32 + 1, seq.max_frame_height_minus_1 as u32 + 1);
        if (w, h) != (self.s.w, self.s.h) {
            self.slots = [None; 8];
            self.s.reshape(w, h)?;
        }
        self.seq = Some(seq);
        Ok(())
    }

    fn begin(&mut self, hdr: FrameHeaderObu, tag: u64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        if hdr.show_existing_frame {
            let s = self.slots[hdr.frame_to_show_map_idx as usize].ok_or_else(|| anyhow!("AV1: shows an empty slot"))?;
            self.s.emit(self.s.surfaces[s], hdr.upscaled_width, hdr.frame_height, tag, out)?;
            if hdr.frame_type as u32 == 0 {
                // A shown key frame refreshes every slot (7.21).
                for i in 0..8 {
                    if hdr.refresh_frame_flags & (1 << i) != 0 {
                        self.slots[i] = Some(s);
                    }
                }
            }
            self.parser.ref_frame_update(&hdr).map_err(|e| anyhow!("AV1: {e}"))?;
            return Ok(());
        }
        let surface = self.free_surface()?;
        let pic = self.pic_param(&hdr, surface)?;
        self.cur = Some(Current { hdr, surface, pic: bytes_of(&pic).to_vec(), groups: vec![] });
        Ok(())
    }

    fn pic_param(&self, hdr: &FrameHeaderObu, surface: usize) -> Result<va::VADecPictureParameterBufferAV1> {
        let seq = self.seq.as_ref().ok_or_else(|| anyhow!("AV1: a frame before the sequence header"))?;
        // SAFETY: plain C data.
        let mut p: va::VADecPictureParameterBufferAV1 = unsafe { std::mem::zeroed() };
        p.profile = seq.seq_profile as u8;
        p.order_hint_bits_minus_1 = seq.order_hint_bits_minus_1 as u8;
        p.bit_depth_idx = match seq.bit_depth {
            BitDepth::Depth8 => 0,
            BitDepth::Depth10 => 1,
            BitDepth::Depth12 => 2,
        };
        p.matrix_coefficients = seq.color_config.matrix_coefficients as u8;
        let cc = &seq.color_config;
        // SAFETY: plain C data.
        let mut f: va::_VADecPictureParameterBufferAV1__bindgen_ty_1__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        f.set_still_picture(seq.still_picture as u32);
        f.set_use_128x128_superblock(seq.use_128x128_superblock as u32);
        f.set_enable_filter_intra(seq.enable_filter_intra as u32);
        f.set_enable_intra_edge_filter(seq.enable_intra_edge_filter as u32);
        f.set_enable_interintra_compound(seq.enable_interintra_compound as u32);
        f.set_enable_masked_compound(seq.enable_masked_compound as u32);
        f.set_enable_dual_filter(seq.enable_dual_filter as u32);
        f.set_enable_order_hint(seq.enable_order_hint as u32);
        f.set_enable_jnt_comp(seq.enable_jnt_comp as u32);
        f.set_enable_cdef(seq.enable_cdef as u32);
        f.set_mono_chrome(cc.mono_chrome as u32);
        f.set_color_range(cc.color_range as u32);
        f.set_subsampling_x(cc.subsampling_x as u32);
        f.set_subsampling_y(cc.subsampling_y as u32);
        f.set_chroma_sample_position(cc.chroma_sample_position as u32);
        f.set_film_grain_params_present(seq.film_grain_params_present as u32);
        p.seq_info_fields.fields = f;
        p.current_frame = self.s.surfaces[surface];
        p.current_display_picture = INVALID;
        p.frame_width_minus1 = (hdr.upscaled_width - 1) as u16;
        p.frame_height_minus1 = (hdr.frame_height - 1) as u16;
        for i in 0..8 {
            p.ref_frame_map[i] = self.slots[i].map(|s| self.s.surfaces[s]).unwrap_or(INVALID);
        }
        for i in 0..7 {
            p.ref_frame_idx[i] = hdr.ref_frame_idx[i];
        }
        p.primary_ref_frame = hdr.primary_ref_frame as u8;
        p.order_hint = hdr.order_hint as u8;
        let seg = &hdr.segmentation_params;
        // SAFETY: plain C data.
        let mut sf: va::_VASegmentationStructAV1__bindgen_ty_1__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        sf.set_enabled(seg.segmentation_enabled as u32);
        sf.set_update_map(seg.segmentation_update_map as u32);
        sf.set_temporal_update(seg.segmentation_temporal_update as u32);
        sf.set_update_data(seg.segmentation_update_data as u32);
        p.seg_info.segment_info_fields.bits = sf;
        for i in 0..8 {
            let mut mask = 0u8;
            for j in 0..8 {
                if seg.feature_enabled[i][j] {
                    mask |= 1 << j;
                }
                p.seg_info.feature_data[i][j] = seg.feature_data[i][j];
            }
            p.seg_info.feature_mask[i] = mask;
        }
        let ti = &hdr.tile_info;
        p.tile_cols = ti.tile_cols as u8;
        p.tile_rows = ti.tile_rows as u8;
        for i in 0..63 {
            p.width_in_sbs_minus_1[i] = ti.width_in_sbs_minus_1[i] as u16;
            p.height_in_sbs_minus_1[i] = ti.height_in_sbs_minus_1[i] as u16;
        }
        p.tile_count_minus_1 = (ti.tile_cols * ti.tile_rows).saturating_sub(1) as u16;
        p.context_update_tile_id = ti.context_update_tile_id as u16;
        // SAFETY: plain C data.
        let mut pf: va::_VADecPictureParameterBufferAV1__bindgen_ty_2__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        pf.set_frame_type(hdr.frame_type as u32);
        pf.set_show_frame(hdr.show_frame as u32);
        pf.set_showable_frame(hdr.showable_frame as u32);
        pf.set_error_resilient_mode(hdr.error_resilient_mode as u32);
        pf.set_disable_cdf_update(hdr.disable_cdf_update as u32);
        pf.set_allow_screen_content_tools(hdr.allow_screen_content_tools);
        pf.set_force_integer_mv(hdr.force_integer_mv);
        pf.set_allow_intrabc(hdr.allow_intrabc as u32);
        pf.set_use_superres(hdr.use_superres as u32);
        pf.set_allow_high_precision_mv(hdr.allow_high_precision_mv as u32);
        pf.set_is_motion_mode_switchable(hdr.is_motion_mode_switchable as u32);
        pf.set_use_ref_frame_mvs(hdr.use_ref_frame_mvs as u32);
        pf.set_disable_frame_end_update_cdf(hdr.disable_frame_end_update_cdf as u32);
        pf.set_uniform_tile_spacing_flag(ti.uniform_tile_spacing_flag as u32);
        pf.set_allow_warped_motion(hdr.allow_warped_motion as u32);
        p.pic_info_fields.bits = pf;
        p.superres_scale_denominator = hdr.superres_denom as u8;
        p.interp_filter = hdr.interpolation_filter as u8;
        let lf = &hdr.loop_filter_params;
        p.filter_level = [lf.loop_filter_level[0], lf.loop_filter_level[1]];
        p.filter_level_u = lf.loop_filter_level[2];
        p.filter_level_v = lf.loop_filter_level[3];
        // SAFETY: plain C data.
        let mut lff: va::_VADecPictureParameterBufferAV1__bindgen_ty_3__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        lff.set_sharpness_level(lf.loop_filter_sharpness);
        lff.set_mode_ref_delta_enabled(lf.loop_filter_delta_enabled as u8);
        lff.set_mode_ref_delta_update(lf.loop_filter_delta_update as u8);
        p.loop_filter_info_fields.bits = lff;
        p.ref_deltas = lf.loop_filter_ref_deltas;
        p.mode_deltas = lf.loop_filter_mode_deltas;
        let q = &hdr.quantization_params;
        p.base_qindex = q.base_q_idx as u8;
        p.y_dc_delta_q = q.delta_q_y_dc as i8;
        p.u_dc_delta_q = q.delta_q_u_dc as i8;
        p.u_ac_delta_q = q.delta_q_u_ac as i8;
        p.v_dc_delta_q = q.delta_q_v_dc as i8;
        p.v_ac_delta_q = q.delta_q_v_ac as i8;
        // SAFETY: plain C data.
        let mut qm: va::_VADecPictureParameterBufferAV1__bindgen_ty_4__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        qm.set_using_qmatrix(q.using_qmatrix as u16);
        qm.set_qm_y(q.qm_y as u16);
        qm.set_qm_u(q.qm_u as u16);
        qm.set_qm_v(q.qm_v as u16);
        p.qmatrix_fields.bits = qm;
        // SAFETY: plain C data.
        let mut mc: va::_VADecPictureParameterBufferAV1__bindgen_ty_5__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        mc.set_delta_q_present_flag(q.delta_q_present as u32);
        mc.set_log2_delta_q_res(q.delta_q_res);
        mc.set_delta_lf_present_flag(lf.delta_lf_present as u32);
        mc.set_log2_delta_lf_res(lf.delta_lf_res as u32);
        mc.set_delta_lf_multi(lf.delta_lf_multi as u32);
        mc.set_tx_mode(hdr.tx_mode as u32);
        mc.set_reference_select(hdr.reference_select as u32);
        mc.set_reduced_tx_set_used(hdr.reduced_tx_set as u32);
        mc.set_skip_mode_present(hdr.skip_mode_present as u32);
        p.mode_control_fields.bits = mc;
        let cdef = &hdr.cdef_params;
        p.cdef_damping_minus_3 = (cdef.cdef_damping - 3) as u8;
        p.cdef_bits = cdef.cdef_bits as u8;
        for i in 0..(1usize << cdef.cdef_bits) {
            let sy = if cdef.cdef_y_sec_strength[i] == 4 { 3 } else { cdef.cdef_y_sec_strength[i] };
            let suv = if cdef.cdef_uv_sec_strength[i] == 4 { 3 } else { cdef.cdef_uv_sec_strength[i] };
            p.cdef_y_strengths[i] = (((cdef.cdef_y_pri_strength[i] & 0xf) << 2) | (sy & 3)) as u8;
            p.cdef_uv_strengths[i] = (((cdef.cdef_uv_pri_strength[i] & 0xf) << 2) | (suv & 3)) as u8;
        }
        let lr = &hdr.loop_restoration_params;
        // SAFETY: plain C data.
        let mut lrf: va::_VADecPictureParameterBufferAV1__bindgen_ty_6__bindgen_ty_1 = unsafe { std::mem::zeroed() };
        lrf.set_yframe_restoration_type(lr.frame_restoration_type[0] as u16);
        lrf.set_cbframe_restoration_type(lr.frame_restoration_type[1] as u16);
        lrf.set_crframe_restoration_type(lr.frame_restoration_type[2] as u16);
        lrf.set_lr_unit_shift(lr.lr_unit_shift as u16);
        lrf.set_lr_uv_shift(lr.lr_uv_shift as u16);
        p.loop_restoration_fields.bits = lrf;
        let gm = &hdr.global_motion_params;
        for i in 1..=7 {
            let w = &mut p.wm[i - 1];
            w.wmtype = match gm.gm_type[i] {
                WarpModelType::Identity => 0,
                WarpModelType::Translation => 1,
                WarpModelType::RotZoom => 2,
                WarpModelType::Affine => 3,
            };
            for k in 0..6 {
                w.wmmat[k] = gm.gm_params[i][k];
            }
            w.invalid = (!gm.warp_valid[i]) as u8;
        }
        Ok(p)
    }

    fn tile_group(&mut self, tg: TileGroupObu) -> Result<()> {
        let cur = self.cur.as_mut().ok_or_else(|| anyhow!("AV1: a tile group without a frame header"))?;
        let mut params = vec![];
        for t in &tg.tiles {
            // SAFETY: plain C data.
            let mut sp: va::VASliceParameterBufferAV1 = unsafe { std::mem::zeroed() };
            sp.slice_data_size = t.tile_size;
            sp.slice_data_offset = t.tile_offset;
            sp.tile_row = t.tile_row as u16;
            sp.tile_column = t.tile_col as u16;
            sp.tg_start = tg.tg_start as u16;
            sp.tg_end = tg.tg_end as u16;
            params.extend_from_slice(bytes_of(&sp));
        }
        cur.groups.push((params, tg.tiles.len(), tg.obu.as_ref().to_vec()));
        Ok(())
    }

    /// Decode the frame, show it, refresh the reference slots (7.20).
    fn finish(&mut self, tag: u64, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let Some(cur) = self.cur.take() else { return Ok(()) };
        let target = self.s.surfaces[cur.surface];
        let mut bufs: Vec<(i32, usize, usize, &[u8])> = vec![(BUF_PICTURE, cur.pic.len(), 1, &cur.pic)];
        for (params, n, data) in &cur.groups {
            bufs.push((BUF_SLICE_PARAM, std::mem::size_of::<va::VASliceParameterBufferAV1>(), *n, params));
            bufs.push((BUF_SLICE_DATA, data.len(), 1, data));
        }
        self.s.render_arrays(target, &bufs)?;
        let hdr = &cur.hdr;
        for i in 0..8 {
            if hdr.refresh_frame_flags & (1 << i) != 0 {
                self.slots[i] = Some(cur.surface);
            }
        }
        if hdr.show_frame {
            self.s.emit(target, hdr.upscaled_width, hdr.frame_height, tag, out)?;
        }
        self.parser.ref_frame_update(hdr).map_err(|e| anyhow!("AV1: {e}"))?;
        Ok(())
    }
}

impl Decoder for Av1 {
    fn decode(&mut self, sample: &[u8], tag: u64, _order: i64, first: bool, out: &mut dyn FnMut(Picture<'_>)) -> Result<()> {
        let mut data = sample.to_vec();
        if first && !self.config_obus.is_empty() {
            data = [self.config_obus.as_slice(), sample].concat();
        }
        let r = (|| -> Result<()> {
            let mut pos = 0;
            while pos < data.len() {
                let obu = match self.parser.read_obu(&data[pos..]).map_err(|e| anyhow!("AV1 OBU: {e}"))? {
                    ObuAction::Process(o) => o,
                    ObuAction::Drop(n) => {
                        pos += n as usize;
                        continue;
                    }
                };
                pos += obu.bytes_used.max(1);
                let parsed = self.parser.parse_obu(obu).map_err(|e| anyhow!("AV1 OBU: {e}"))?;
                if std::env::var_os("RETINA_HWDEC_TRACE").is_some() {
                    match &parsed {
                        ParsedObu::Frame(f) => eprintln!(
                            "tag {tag} FRAME type {} show {} sef {} refresh {:#x} refs {:?} oh {} prim {} tiles {}",
                            f.header.frame_type as u32,
                            f.header.show_frame,
                            f.header.show_existing_frame,
                            f.header.refresh_frame_flags,
                            f.header.ref_frame_idx,
                            f.header.order_hint,
                            f.header.primary_ref_frame,
                            f.tile_group.tiles.len()
                        ),
                        ParsedObu::FrameHeader(h) => eprintln!(
                            "tag {tag} FRAME_HEADER type {} show {} sef {} map {} refresh {:#x}",
                            h.frame_type as u32, h.show_frame, h.show_existing_frame, h.frame_to_show_map_idx, h.refresh_frame_flags
                        ),
                        ParsedObu::TileGroup(t) => eprintln!("tag {tag} TILE_GROUP {}..{} tiles {}", t.tg_start, t.tg_end, t.tiles.len()),
                        o => eprintln!("tag {tag} {:?}", o.obu_type()),
                    }
                }
                match parsed {
                    ParsedObu::SequenceHeader(seq) => self.sequence(seq)?,
                    ParsedObu::FrameHeader(hdr) => {
                        self.finish(tag, out)?;
                        self.begin(hdr, tag, out)?;
                    }
                    ParsedObu::TileGroup(tg) => self.tile_group(tg)?,
                    ParsedObu::Frame(f) => {
                        self.finish(tag, out)?;
                        self.begin(f.header, tag, out)?;
                        self.tile_group(f.tile_group)?;
                        self.finish(tag, out)?;
                    }
                    ParsedObu::TileList => bail!("AV1 large-scale tiles are not wired up"),
                    _ => {}
                }
            }
            // A temporal unit ends with its last frame.
            self.finish(tag, out)
        })();
        if r.is_err() {
            self.cur = None;
        }
        r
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
