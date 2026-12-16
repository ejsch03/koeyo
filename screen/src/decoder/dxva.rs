//! What the GPU's decoder is told, as `dxva.h` lays it out.

use crate::hevc::{MOST_TILES, Start};

/// Goes before each slice.
pub const MARK: [u8; 3] = [0, 0, 1];

/// No picture.
const NONE: u8 = 0xff;

/// The pictures that one refers to, as places in the decoder's texture.
#[derive(Default)]
pub struct References {
    /// Those it's predicted from.
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    pub long_term_used: Vec<u8>,
    /// All that are for the long term.
    pub long_term: Vec<u8>,
}

/// `DXVA_PicParams_HEVC`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PicParams {
    width_in_min_cbs: u16,
    height_in_min_cbs: u16,
    format_and_sequence: u16,
    current: u8,
    max_dec_pic_buffering_minus1: u8,
    log2_min_cb_minus3: u8,
    log2_diff_max_min_cb: u8,
    log2_min_tb_minus2: u8,
    log2_diff_max_min_tb: u8,
    max_transform_depth_inter: u8,
    max_transform_depth_intra: u8,
    short_term_sets: u8,
    long_term_pictures: u8,
    ref_idx_default_minus1: [u8; 2],
    init_qp_minus26: i8,
    other_pictures: u8,
    short_term_bits: u16,
    reserved2: u16,
    tools: u32,
    settings: u32,
    cb_qp_offset: i8,
    cr_qp_offset: i8,
    tile_columns_minus1: u8,
    tile_rows_minus1: u8,
    column_width_minus1: [u16; MOST_TILES.0 - 1],
    row_height_minus1: [u16; MOST_TILES.1 - 1],
    cu_qp_delta_depth: u8,
    beta_offset_div2: i8,
    tc_offset_div2: i8,
    log2_parallel_merge_minus2: u8,
    order: i32,
    references: [u8; 15],
    reserved5: u8,
    orders: [i32; 15],
    short_before: [u8; 8],
    short_after: [u8; 8],
    long_term: [u8; 8],
    reserved6: u16,
    reserved7: u16,
    number: u32,
}

const _: () = assert!(size_of::<PicParams>() == 232);

/// Puts values into as many bits each, the lowest first.
fn pack(fields: &[(u32, u32)]) -> u32 {
    let mut at = 0;
    fields.iter().fold(0, |packed, &(value, bits)| {
        let packed = packed | (value & ((1 << bits) - 1)) << at;
        at += bits;
        packed
    })
}

impl PicParams {
    /// For the picture that goes to `place` and has that `order`, with the pictures that are
    /// kept: their places and orders.
    pub fn new(
        start: &Start,
        (place, order): (u8, i32),
        kept: &[(u8, i32)],
        references: &References,
        number: u32,
    ) -> Self {
        let (sps, pps) = (start.sps, start.pps);
        let flag = |flag: bool| (u32::from(flag), 1);
        let cb = 3 + sps.log2_min_cb_minus3;
        let pcm = sps.pcm.unwrap_or_default();
        let tiles = pps.tiles.clone().unwrap_or_default();
        let uniform = tiles.sizes.is_none();
        let mut params = Self {
            width_in_min_cbs: (sps.coded.0 >> cb) as u16,
            height_in_min_cbs: (sps.coded.1 >> cb) as u16,
            // 4:2:0 with 8 bits.
            format_and_sequence: pack(&[
                (1, 2),
                (0, 1),
                (0, 3),
                (0, 3),
                (sps.log2_max_poc_lsb - 4, 4),
            ]) as u16,
            current: place,
            max_dec_pic_buffering_minus1: sps.max_dec_pic_buffering_minus1,
            log2_min_cb_minus3: sps.log2_min_cb_minus3,
            log2_diff_max_min_cb: sps.log2_diff_max_min_cb,
            log2_min_tb_minus2: sps.log2_min_tb_minus2,
            log2_diff_max_min_tb: sps.log2_diff_max_min_tb,
            max_transform_depth_inter: sps.max_transform_depth_inter,
            max_transform_depth_intra: sps.max_transform_depth_intra,
            short_term_sets: sps.short_term.len() as u8,
            long_term_pictures: sps.long_term.as_ref().map_or(0, Vec::len) as u8,
            ref_idx_default_minus1: pps.ref_idx_default_minus1,
            init_qp_minus26: pps.init_qp_minus26,
            other_pictures: start.other_pictures,
            short_term_bits: start.short_term_bits,
            tools: pack(&[
                (0, 1), // scaling lists
                flag(sps.amp),
                flag(sps.sao),
                flag(sps.pcm.is_some()),
                (pcm.depth_luma_minus1.into(), 4),
                (pcm.depth_chroma_minus1.into(), 4),
                (pcm.log2_min_cb_minus3.into(), 2),
                (pcm.log2_diff_max_min_cb.into(), 2),
                flag(pcm.loop_filter_disabled),
                flag(sps.long_term.is_some()),
                flag(sps.temporal_mvp),
                flag(sps.strong_intra_smoothing),
                flag(pps.dependent_slices),
                flag(pps.output_flag_present),
                (pps.extra_slice_header_bits.into(), 3),
                flag(pps.sign_data_hiding),
                flag(pps.cabac_init_present),
            ]),
            settings: pack(&[
                flag(pps.constrained_intra_pred),
                flag(pps.transform_skip),
                flag(pps.cu_qp_delta_depth.is_some()),
                flag(pps.slice_chroma_qp_offsets),
                flag(pps.weighted_pred),
                flag(pps.weighted_bipred),
                flag(pps.transquant_bypass),
                flag(pps.tiles.is_some()),
                flag(pps.entropy_coding_sync),
                flag(uniform),
                flag(pps.tiles.is_none() || tiles.loop_filter_across),
                flag(pps.loop_filter_across_slices),
                flag(pps.deblocking_override),
                flag(pps.deblocking_disabled),
                flag(pps.lists_modification),
                flag(pps.slice_header_extension),
                flag(start.irap),
                flag(start.idr),
                flag(start.irap), // it's predicted from no other
            ]),
            cb_qp_offset: pps.cb_qp_offset,
            cr_qp_offset: pps.cr_qp_offset,
            tile_columns_minus1: tiles.columns_minus1,
            tile_rows_minus1: tiles.rows_minus1,
            cu_qp_delta_depth: pps.cu_qp_delta_depth.unwrap_or(0),
            beta_offset_div2: pps.beta_offset_div2,
            tc_offset_div2: pps.tc_offset_div2,
            log2_parallel_merge_minus2: pps.log2_parallel_merge_minus2,
            order,
            references: [NONE; 15],
            short_before: [NONE; 8],
            short_after: [NONE; 8],
            long_term: [NONE; 8],
            number,
            ..Self::default()
        };
        if let Some((columns, rows)) = &tiles.sizes {
            for (to, from) in params.column_width_minus1.iter_mut().zip(columns) {
                *to = *from;
            }
            for (to, from) in params.row_height_minus1.iter_mut().zip(rows) {
                *to = *from;
            }
        }
        for (i, &(place, order)) in kept.iter().take(15).enumerate() {
            let long_term = u8::from(references.long_term.contains(&place));
            params.references[i] = place | long_term << 7;
            params.orders[i] = order;
        }
        let lists = [
            (&mut params.short_before, &references.before),
            (&mut params.short_after, &references.after),
            (&mut params.long_term, &references.long_term_used),
        ];
        for (list, places) in lists {
            for (to, place) in list.iter_mut().zip(places) {
                let at = kept.iter().position(|(kept, _)| kept == place);
                *to = at.map_or(NONE, |at| at as u8);
            }
        }
        params
    }
}

/// `DXVA_Slice_HEVC_Short`
#[repr(C, packed)]
pub struct Slice {
    at: u32,
    len: u32,
    chopping: u16,
}

const _: () = assert!(size_of::<Slice>() == 10);

impl Slice {
    pub const fn new(at: usize, len: usize) -> Self {
        Self {
            at: at as u32,
            len: len as u32,
            chopping: 0,
        }
    }

    pub const fn add(&mut self, len: usize) {
        self.len += len as u32;
    }
}
