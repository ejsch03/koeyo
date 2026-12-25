//! Decodes HEVC on the GPU, through VA-API.

use super::{
    egl::{Image, gl},
    gpu::{Gpu, Upload},
    va::{self, *},
};
use crate::hevc::{self, Order, Sets, Slice, Start, nal};
use anyhow::{Context as _, Result, ensure};
use std::sync::Arc;

pub use hevc::Color;

/// No picture, in lists of them.
const NONE: u8 = 0xff;

/// A decoded picture, for shaders to read: its brightness, and its colors in half the size.
pub struct Planes {
    pub images: [Image; 2],
    /// How large it is; the picture may be smaller.
    pub room: (u32, u32),
}

/// A decoded picture.
pub struct Picture<'a> {
    /// It stays as it is until the next one.
    pub texture: &'a Arc<Planes>,
    /// What to see of it, from the top left.
    pub size: (u32, u32),
    pub color: Color,
}

/// Decodes one stream. It shows each picture as it's decoded, so it takes streams that have
/// them in order.
pub struct Decoder {
    gpu: Gpu,
    sets: Sets,
    order: Order,
    session: Option<Session>,
    /// Pictures get to whoever draws them through the CPU: it's not the same GPU, say.
    copies: bool,
}

/// What's made for pictures of one size.
struct Session {
    session: va::Session,
    /// Where it decodes to.
    places: Vec<Place>,
    /// Which one was decoded last.
    shown: usize,
    /// Copies of that for whoever draws, if it has to be copied.
    copy: Option<(Upload, Upload, Arc<Planes>)>,
    coded: (u32, u32),
}

/// One picture that the decoder keeps.
struct Place {
    surface: Surface,
    /// The same, for whoever draws.
    planes: Option<Arc<Planes>>,
    /// Its order, if it may still be predicted from.
    kept: Option<i32>,
}

/// The pictures that one refers to, as places.
#[derive(Default)]
struct References {
    /// Those it's predicted from.
    before: Vec<usize>,
    after: Vec<usize>,
    long_term_used: Vec<usize>,
    /// All that are for the long term.
    long_term: Vec<usize>,
}

impl Decoder {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        ensure!(gpu.video.can(va::DECODE), "the GPU can't decode HEVC");
        Ok(Self {
            gpu: gpu.clone(),
            sets: Sets::default(),
            order: Order::default(),
            session: None,
            copies: false,
        })
    }

    /// Has pictures copied, as if whoever draws couldn't read them otherwise.
    #[cfg(test)]
    pub const fn copy(&mut self) {
        self.copies = true;
    }

    /// Decodes a picture, all of it.
    pub fn decode(&mut self, data: &[u8]) -> Result<Picture<'_>> {
        let mut units = Vec::new();
        for unit in hevc::units(data) {
            self.sets.take(unit)?;
            if nal::SLICES.contains(&hevc::kind(unit)) {
                units.push(unit);
            }
        }
        let first = units.first().context("there's no picture")?;
        let start = Start::read(first, &self.sets)?.context("the picture has no start")?;
        let mut slices: Vec<(Slice, &[u8])> = Vec::with_capacity(units.len());
        for unit in units {
            let last = slices.last().map(|(slice, _)| slice);
            slices.push((Slice::read(unit, &start, last)?, unit));
        }
        let order = self.order.count(&start);
        if !self.session.as_ref().is_some_and(|s| s.fits(&start)) {
            ensure!(start.irap, "there's nothing to start from");
            self.session = None; // (it needs much memory)
        }
        let session = match &mut self.session {
            Some(session) => session,
            none => none.insert(Session::new(&self.gpu, &start)?),
        };
        session.decode(&start, order, &slices)?;
        if !self.copies
            && let Err(e) = session.share(&self.gpu)
        {
            tracing::warn!("decoded pictures are copied: {e:#}");
            self.copies = true;
        }
        let (size, color) = (start.sps.size, start.sps.color);
        let texture = match self.copies {
            true => session.copy(&self.gpu)?,
            false => (session.places[session.shown].planes.as_ref()).context("it isn't shared")?,
        };
        Ok(Picture {
            texture,
            size,
            color,
        })
    }
}

/// How many pictures there's a place for: those that are kept, the one that's decoded, and the
/// one that shows, which may not be kept anymore.
fn needed(start: &Start) -> usize {
    usize::from(start.sps.max_dec_pic_buffering_minus1) + 3
}

impl Session {
    fn fits(&self, start: &Start) -> bool {
        self.coded == start.sps.coded && self.places.len() >= needed(start)
    }

    fn new(gpu: &Gpu, start: &Start) -> Result<Self> {
        let coded = start.sps.coded;
        let hint = VA_SURFACE_ATTRIB_USAGE_HINT_DECODER | VA_SURFACE_ATTRIB_USAGE_HINT_EXPORT;
        let surfaces = gpu.video.surfaces(coded, needed(start), hint)?;
        let format = [(VAConfigAttribRTFormat, VA_RT_FORMAT_YUV420)];
        let session = va::Session::new(&gpu.video, va::DECODE, &format, coded, &surfaces);
        let place = |surface| Place {
            surface,
            planes: None,
            kept: None,
        };
        Ok(Self {
            session: session.context("opening the decoder")?,
            places: surfaces.into_iter().map(place).collect(),
            shown: 0,
            copy: None,
            coded,
        })
    }

    fn decode(&mut self, start: &Start, order: i32, slices: &[(Slice, &[u8])]) -> Result<()> {
        let references = self.refer(start, order)?;
        let free =
            |(i, place): (usize, &Place)| (place.kept.is_none() && i != self.shown).then_some(i);
        let place = self.places.iter().enumerate().find_map(free);
        let place = place.context("there's no place for the picture")?;
        let kept: Vec<_> = (self.places.iter().enumerate())
            .filter_map(|(i, place)| Some((i, place.kept?)))
            .collect();
        ensure!(kept.len() <= 15, "there are too many references");

        let session = &self.session;
        let about = self.describe(start, (place, order), &kept, &references);
        let mut buffers = vec![session.buffer(VAPictureParameterBufferType, &about)?];
        // Which picture lists are made of, as places in what was just told.
        let used = [
            [&references.before[..], &references.after].concat(),
            [&references.after[..], &references.before].concat(),
        ]
        .map(|used| {
            let all = used.into_iter().chain(references.long_term_used.clone());
            all.filter_map(|place| kept.iter().position(|(kept, _)| *kept == place))
                .map(|at| at as u8)
                .collect::<Vec<_>>()
        });
        for (i, (slice, unit)) in slices.iter().enumerate() {
            let params = describe_slice(slice, unit, &used, i + 1 == slices.len())?;
            buffers.push(session.buffer(VASliceParameterBufferType, &params)?);
            buffers.push(session.buffer_of(VASliceDataBufferType, unit)?);
        }
        let target = &self.places[place].surface;
        session.run(target, &buffers.iter().collect::<Vec<_>>())?;
        target.wait().context("decoding")?;
        self.places[place].kept = Some(order);
        self.shown = place;
        Ok(())
    }

    /// Finds the pictures that this one refers to, and lets go of those that it doesn't: none
    /// later does either.
    fn refer(&mut self, start: &Start, order: i32) -> Result<References> {
        let mut references = References::default();
        let mut needed = vec![false; self.places.len()];
        if start.idr {
            self.places.iter_mut().for_each(|place| place.kept = None);
            return Ok(references);
        }
        let cycle = 1 << start.sps.log2_max_poc_lsb;
        let mut find = |order: i32, whole: bool| {
            let place = self.places.iter().position(|place| {
                place.kept.is_some_and(|kept| match whole {
                    true => kept == order,
                    false => kept.rem_euclid(cycle) == order,
                })
            });
            if let Some(place) = place {
                needed[place] = true;
            }
            place
        };
        let short = [
            (&start.short_term.before, &mut references.before),
            (&start.short_term.after, &mut references.after),
        ];
        for (pictures, list) in short {
            for &(away, used) in pictures {
                let place = find(order.wrapping_add(away), true);
                if used {
                    list.push(place.context("what it's predicted from is missing")?);
                }
            }
        }
        for &(of, whole, used) in &start.long_term {
            let of = if whole { order.wrapping_add(of) } else { of };
            let place = find(of, whole);
            references.long_term.extend(place);
            if used {
                let place = place.context("what it's predicted from is missing")?;
                references.long_term_used.push(place);
            }
        }
        for (place, needed) in self.places.iter_mut().zip(needed) {
            if !needed {
                place.kept = None;
            }
        }
        Ok(references)
    }

    /// What the decoder is told of a picture that goes to `place` and has that `order`, with the
    /// pictures that are kept: their places and orders.
    fn describe(
        &self,
        start: &Start,
        (place, order): (usize, i32),
        kept: &[(usize, i32)],
        references: &References,
    ) -> VAPictureParameterBufferHEVC {
        let (sps, pps) = (start.sps, start.pps);
        let picture = |place: usize, order, flags| VAPictureHEVC {
            picture_id: self.places[place].surface.id,
            pic_order_cnt: order,
            flags,
            ..Default::default()
        };
        let mut all = [NO_PICTURE; 15];
        for (to, &(place, order)) in all.iter_mut().zip(kept) {
            let lists = [
                (&references.before, VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE),
                (&references.after, VA_PICTURE_HEVC_RPS_ST_CURR_AFTER),
                (&references.long_term_used, VA_PICTURE_HEVC_RPS_LT_CURR),
                (&references.long_term, VA_PICTURE_HEVC_LONG_TERM_REFERENCE),
            ];
            let flags = lists.iter().filter(|(list, _)| list.contains(&place));
            *to = picture(place, order, flags.fold(0, |all, (_, flag)| all | flag));
        }

        let mut tools = _VAPictureParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        tools.set_chroma_format_idc(1);
        tools.set_pcm_enabled_flag(sps.pcm.is_some().into());
        tools.set_transform_skip_enabled_flag(pps.transform_skip.into());
        tools.set_amp_enabled_flag(sps.amp.into());
        tools.set_strong_intra_smoothing_enabled_flag(sps.strong_intra_smoothing.into());
        tools.set_sign_data_hiding_enabled_flag(pps.sign_data_hiding.into());
        tools.set_constrained_intra_pred_flag(pps.constrained_intra_pred.into());
        tools.set_cu_qp_delta_enabled_flag(pps.cu_qp_delta_depth.is_some().into());
        tools.set_weighted_pred_flag(pps.weighted_pred.into());
        tools.set_weighted_bipred_flag(pps.weighted_bipred.into());
        tools.set_transquant_bypass_enabled_flag(pps.transquant_bypass.into());
        tools.set_tiles_enabled_flag(pps.tiles.is_some().into());
        tools.set_entropy_coding_sync_enabled_flag(pps.entropy_coding_sync.into());
        tools.set_pps_loop_filter_across_slices_enabled_flag(pps.loop_filter_across_slices.into());
        let tiles = pps.tiles.clone().unwrap_or_default();
        let across_tiles = pps.tiles.is_none() || tiles.loop_filter_across;
        tools.set_loop_filter_across_tiles_enabled_flag(across_tiles.into());
        let pcm = sps.pcm.unwrap_or_default();
        tools.set_pcm_loop_filter_disabled_flag(pcm.loop_filter_disabled.into());

        let mut parsing = _VAPictureParameterBufferHEVC__bindgen_ty_2__bindgen_ty_1::default();
        parsing.set_lists_modification_present_flag(pps.lists_modification.into());
        parsing.set_long_term_ref_pics_present_flag(sps.long_term.is_some().into());
        parsing.set_sps_temporal_mvp_enabled_flag(sps.temporal_mvp.into());
        parsing.set_cabac_init_present_flag(pps.cabac_init_present.into());
        parsing.set_output_flag_present_flag(pps.output_flag_present.into());
        parsing.set_dependent_slice_segments_enabled_flag(pps.dependent_slices.into());
        parsing.set_pps_slice_chroma_qp_offsets_present_flag(pps.slice_chroma_qp_offsets.into());
        parsing.set_sample_adaptive_offset_enabled_flag(sps.sao.into());
        parsing.set_deblocking_filter_override_enabled_flag(pps.deblocking_override.into());
        parsing.set_pps_disable_deblocking_filter_flag(pps.deblocking_disabled.into());
        parsing.set_slice_segment_header_extension_present_flag(pps.slice_header_extension.into());
        parsing.set_RapPicFlag(start.irap.into());
        parsing.set_IdrPicFlag(start.idr.into());
        parsing.set_IntraPicFlag(start.irap.into());

        let mut about = VAPictureParameterBufferHEVC {
            CurrPic: picture(place, order, 0),
            ReferenceFrames: all,
            pic_width_in_luma_samples: sps.coded.0 as u16,
            pic_height_in_luma_samples: sps.coded.1 as u16,
            pic_fields: _VAPictureParameterBufferHEVC__bindgen_ty_1 { bits: tools },
            sps_max_dec_pic_buffering_minus1: sps.max_dec_pic_buffering_minus1,
            pcm_sample_bit_depth_luma_minus1: pcm.depth_luma_minus1,
            pcm_sample_bit_depth_chroma_minus1: pcm.depth_chroma_minus1,
            log2_min_luma_coding_block_size_minus3: sps.log2_min_cb_minus3,
            log2_diff_max_min_luma_coding_block_size: sps.log2_diff_max_min_cb,
            log2_min_transform_block_size_minus2: sps.log2_min_tb_minus2,
            log2_diff_max_min_transform_block_size: sps.log2_diff_max_min_tb,
            log2_min_pcm_luma_coding_block_size_minus3: pcm.log2_min_cb_minus3,
            log2_diff_max_min_pcm_luma_coding_block_size: pcm.log2_diff_max_min_cb,
            max_transform_hierarchy_depth_intra: sps.max_transform_depth_intra,
            max_transform_hierarchy_depth_inter: sps.max_transform_depth_inter,
            init_qp_minus26: pps.init_qp_minus26,
            diff_cu_qp_delta_depth: pps.cu_qp_delta_depth.unwrap_or(0),
            pps_cb_qp_offset: pps.cb_qp_offset,
            pps_cr_qp_offset: pps.cr_qp_offset,
            log2_parallel_merge_level_minus2: pps.log2_parallel_merge_minus2,
            num_tile_columns_minus1: tiles.columns_minus1,
            num_tile_rows_minus1: tiles.rows_minus1,
            slice_parsing_fields: _VAPictureParameterBufferHEVC__bindgen_ty_2 { bits: parsing },
            log2_max_pic_order_cnt_lsb_minus4: (sps.log2_max_poc_lsb - 4) as u8,
            num_short_term_ref_pic_sets: sps.short_term.len() as u8,
            num_long_term_ref_pic_sps: sps.long_term.as_ref().map_or(0, Vec::len) as u8,
            num_ref_idx_l0_default_active_minus1: pps.ref_idx_default_minus1[0],
            num_ref_idx_l1_default_active_minus1: pps.ref_idx_default_minus1[1],
            pps_beta_offset_div2: pps.beta_offset_div2,
            pps_tc_offset_div2: pps.tc_offset_div2,
            num_extra_slice_header_bits: pps.extra_slice_header_bits,
            st_rps_bits: start.short_term_bits.into(),
            ..Default::default()
        };
        if pps.tiles.is_some() {
            let block = 8 << sps.log2_min_cb_minus3 << sps.log2_diff_max_min_cb;
            let blocks = (sps.coded.0.div_ceil(block), sps.coded.1.div_ceil(block));
            let (columns, rows) = tiles.sizes.unwrap_or_else(|| {
                (
                    equal(blocks.0, u32::from(tiles.columns_minus1) + 1),
                    equal(blocks.1, u32::from(tiles.rows_minus1) + 1),
                )
            });
            for (to, from) in about.column_width_minus1.iter_mut().zip(columns) {
                *to = from;
            }
            for (to, from) in about.row_height_minus1.iter_mut().zip(rows) {
                *to = from;
            }
        }
        about
    }

    /// Has whoever draws read the picture where it is.
    fn share(&mut self, gpu: &Gpu) -> Result<()> {
        let place = &mut self.places[self.shown];
        // (Each time: Intel's driver may have compressed it.)
        let [luma, chroma] = place.surface.share(false)?;
        if place.planes.is_none() {
            ensure!(
                luma.format == va::LUMA && chroma.format == va::CHROMA,
                "it isn't NV12"
            );
            place.planes = Some(Arc::new(Planes {
                room: luma.size,
                images: [gpu.display.import(&luma)?, gpu.display.import(&chroma)?],
            }));
        }
        Ok(())
    }

    /// Copies the picture for whoever draws.
    fn copy(&mut self, gpu: &Gpu) -> Result<&Arc<Planes>> {
        let room = (
            self.coded.0.next_multiple_of(2),
            self.coded.1.next_multiple_of(2),
        );
        let half = (room.0 / 2, room.1 / 2);
        let (luma, chroma, planes) = match &mut self.copy {
            Some(copy) => copy,
            none => {
                let context = Upload::context(&gpu.display)?;
                let luma = Upload::new(&context, gl::RED, room)?;
                let chroma = Upload::new(&context, gl::RG, half)?;
                let planes = Arc::new(Planes {
                    images: [luma.image()?, chroma.image()?],
                    room,
                });
                none.insert((luma, chroma, planes))
            }
        };
        let pixels = self.places[self.shown].surface.read(room)?;
        let (bright, colors) = pixels.split_at((room.0 * room.1) as usize);
        luma.fill(bright, room.0 as usize)?;
        chroma.fill(colors, room.0 as usize)?;
        Ok(planes)
    }
}

/// The sizes of tiles that are as equal as can be, minus 1. (6.5.1 of the standard.)
fn equal(blocks: u32, count: u32) -> Vec<u16> {
    (0..count)
        .map(|i| ((i + 1) * blocks / count - i * blocks / count).saturating_sub(1) as u16)
        .collect()
}

/// What the decoder is told of a slice. `used` are the pictures that the picture is predicted
/// from, in the order that each list has them.
fn describe_slice(
    slice: &Slice,
    unit: &[u8],
    used: &[Vec<u8>; 2],
    is_last: bool,
) -> Result<VASliceParameterBufferHEVC> {
    let mut lists = [[NONE; 15]; 2];
    let count = 2_usize.saturating_sub(slice.kind.into());
    for (i, (list, used)) in lists.iter_mut().zip(used).enumerate().take(count) {
        ensure!(!used.is_empty(), "it's predicted from nothing");
        let len = usize::from(slice.references_minus1[i]) + 1;
        for (at, to) in list.iter_mut().enumerate().take(len) {
            let from = match &slice.changed[i] {
                Some(changed) => changed.get(at).copied().unwrap_or(0).into(),
                None => at % used.len(),
            };
            *to = *used.get(from).context("there's no such reference")?;
        }
    }

    let mut flags = _VASliceParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
    flags.set_LastSliceOfPic(is_last.into());
    flags.set_dependent_slice_segment_flag(slice.dependent.into());
    flags.set_slice_type(slice.kind.into());
    flags.set_slice_sao_luma_flag(slice.sao_luma.into());
    flags.set_slice_sao_chroma_flag(slice.sao_chroma.into());
    flags.set_mvd_l1_zero_flag(slice.mvd_l1_zero.into());
    flags.set_cabac_init_flag(slice.cabac_init.into());
    flags.set_slice_temporal_mvp_enabled_flag(slice.temporal_mvp.into());
    flags.set_slice_deblocking_filter_disabled_flag(slice.deblocking_disabled.into());
    flags.set_collocated_from_l0_flag((!slice.collocated_from_l1).into());
    flags.set_slice_loop_filter_across_slices_enabled_flag(slice.loop_filter_across.into());

    let weights = &slice.weights;
    let luma = |list: usize| weights.luma[list].map(|(weight, _)| weight);
    let luma_offset = |list: usize| weights.luma[list].map(|(_, offset)| offset);
    let chroma = |list: usize| weights.chroma[list].map(|colors| colors.map(|(it, _)| it));
    let chroma_offset = |list: usize| weights.chroma[list].map(|colors| colors.map(|(_, it)| it));
    Ok(VASliceParameterBufferHEVC {
        slice_data_size: unit.len() as u32,
        slice_data_offset: 0,
        slice_data_flag: VA_SLICE_DATA_FLAG_ALL,
        slice_data_byte_offset: slice.data_at,
        slice_segment_address: slice.address,
        RefPicList: lists,
        LongSliceFlags: _VASliceParameterBufferHEVC__bindgen_ty_1 { fields: flags },
        collocated_ref_idx: match slice.temporal_mvp {
            true => slice.collocated,
            false => NONE,
        },
        num_ref_idx_l0_active_minus1: slice.references_minus1[0],
        num_ref_idx_l1_active_minus1: slice.references_minus1[1],
        slice_qp_delta: slice.qp_delta,
        slice_cb_qp_offset: slice.cb_qp_offset,
        slice_cr_qp_offset: slice.cr_qp_offset,
        slice_beta_offset_div2: slice.beta_offset_div2,
        slice_tc_offset_div2: slice.tc_offset_div2,
        luma_log2_weight_denom: weights.log2_denominator,
        delta_chroma_log2_weight_denom: weights.chroma_log2_denominator_delta,
        delta_luma_weight_l0: luma(0),
        luma_offset_l0: luma_offset(0),
        delta_chroma_weight_l0: chroma(0),
        ChromaOffsetL0: chroma_offset(0),
        delta_luma_weight_l1: luma(1),
        luma_offset_l1: luma_offset(1),
        delta_chroma_weight_l1: chroma(1),
        ChromaOffsetL1: chroma_offset(1),
        five_minus_max_num_merge_cand: slice.five_minus_merge_candidates,
        num_entry_point_offsets: slice.entry_points,
        slice_data_num_emu_prevn_bytes: slice.left_out,
        ..Default::default()
    })
}

#[cfg(test)]
#[path = "../decoder/tests.rs"]
mod tests;

#[cfg(test)]
mod copied {
    use super::*;
    use crate::{
        encoder::{Encoder, EncoderConfig, Source},
        testing::{self, Scene},
    };

    /// Not every GPU lets others read what it decoded, as it is. What's copied then is the same.
    #[test]
    fn copied_pictures_are_the_same() {
        for gpu in testing::gpus() {
            let size = (1282, 718);
            let mut scene = Scene::new(&gpu, size);
            let source = Source {
                gpu: gpu.clone(),
                texture: scene.texture.clone(),
                size,
            };
            let cfg = EncoderConfig {
                bitrate: 20_000_000,
                fps: 60,
            };
            let Ok(mut encoder) = Encoder::new(&source, &cfg) else {
                continue; // it only decodes
            };
            let mut decoders = [(); 2].map(|()| Decoder::new(&gpu).unwrap());
            decoders[1].copy();
            for id in 0..20 {
                scene.draw(id);
                let mut data = Vec::new();
                encoder.encode(&scene.texture, &mut data, id).unwrap();
                encoder.release().unwrap();
                let [shared, copied] = decoders.each_mut().map(|decoder| {
                    let picture = decoder.decode(&data).unwrap();
                    let texture = picture.texture.clone();
                    testing::luma(&gpu, &texture, picture.size)
                });
                assert!(shared == copied, "{}: picture {id}", gpu.name);
                assert!(testing::psnr(&scene.luma(), &copied) > 25.0);
            }
        }
    }
}
