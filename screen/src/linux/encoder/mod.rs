//! The encoders in AMD's and Intel's GPUs, through VA-API.
//!
//! They're told which pictures to keep, and which one of those to predict each from. So what
//! viewers lost is repaired as with NVENC: by a picture that's predicted from an older one.

mod headers;

use super::{
    convert::{Converter, Output},
    gpu::{Gpu, Texture},
    va::{self, *},
};
use crate::encoder::{
    EncoderConfig, LEAST_RISE, Out, Source, references::References, references_kept,
};
use anyhow::{Context as _, Result, ensure};
use headers::{INIT_QP, MERGE_CANDIDATES, Stream};
use std::time::Duration;
use tracing::{debug, info};

/// Nobody sees a difference to pictures that are finer than with this QP, so none get any finer.
/// (As with NVENC.)
const FINEST_QP: u32 = 20;

/// How many bits a pixel had by the time that a picture is good, at least: from there on, encoding
/// it again would add nothing visible. (Pages of text have from 42 dB on by then.)
const GOOD: f64 = 3.3;

/// With this QP, a picture is good whatever it took. Only AMD's encoders say which one it was.
const GOOD_QP: u32 = 24;

/// Pictures' sizes are rounded up to this, as some of AMD's encoders take no others.
const ALIGNED: (u32, u32) = (64, 16);

/// One encoding session of an HEVC stream.
pub struct Encoder {
    gpu: Gpu,
    converter: Converter,
    /// What it reads.
    input: (Surface, Output),
    /// The pictures as viewers have them, to predict others from.
    places: Vec<Place>,
    coded: Buffer,
    session: Session,
    stream: Stream,
    /// How it's told what to spend.
    rate: Rate,
    /// Which of its presets it uses, if not its own choice.
    speed: Option<u32>,
    fps: u32,
    bitrate: u32,
    /// The bitrate or the like changed since it was told last.
    changed: bool,
    force_keyframe: bool,
    /// The place of the next picture in the order since the last keyframe.
    order: u32,
    /// The last picture's QP, or 0 if that isn't known.
    qp: u32,
    references: References,
}

/// A picture that the encoder keeps, or could.
struct Place {
    surface: Surface,
    /// Its number, and its place in the order, if it's kept.
    kept: Option<(u32, u32)>,
}

/// Ways to say how many bits there are to spend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rate {
    /// So many at most.
    Variable,
    /// As many as that, about.
    Constant,
    /// So many at most, too, and fewer for what's good already. That's for Intel's: with the
    /// others, their encoders hardly make a picture any better once it stands still.
    Quality,
}

impl Rate {
    /// The best that the encoder has, and what VA-API calls it.
    fn best(gpu: &Gpu, modes: u32) -> Result<(Self, u32)> {
        let intel = [(Self::Quality, VA_RC_QVBR), (Self::Constant, VA_RC_CBR)];
        let others = [(Self::Variable, VA_RC_VBR), (Self::Constant, VA_RC_CBR)];
        let known = if gpu.is_intel { intel } else { others };
        let mut known = known.into_iter().filter(|(_, mode)| modes & mode != 0);
        known.next().context("the GPU doesn't keep to a bitrate")
    }

    /// How many pictures' worth of bits one may take at once.
    const fn buffered(self) -> u32 {
        match self {
            Self::Variable => 3,
            // Intel's stay far below the bitrate with less.
            Self::Constant | Self::Quality => 6,
        }
    }
}

/// Which part of the GPU encodes, if there's any.
pub fn way(gpu: &Gpu) -> Option<Way> {
    [va::ENCODE, va::ENCODE_LOW_POWER]
        .into_iter()
        .find(|way| gpu.video.can(*way))
}

/// What the GPU makes use of, as far as it says.
struct Tools {
    block: u32,
    amp: bool,
    sao: bool,
    transform_skip: bool,
}

impl Tools {
    fn of(video: &va::Display, way: Way) -> Self {
        let mut tools = Self {
            // What Intel's take that don't say. (With SAO, what they predict pictures from isn't
            // what viewers have, and each is worse than the one before.)
            block: 32,
            amp: true,
            sao: false,
            transform_skip: false,
        };
        if let Some(value) = video.offers(way, VAConfigAttribEncHEVCFeatures) {
            // SAFETY: that's what the value is.
            let bits = unsafe { VAConfigAttribValEncHEVCFeatures { value }.bits };
            tools.amp = bits.amp() != 0;
            tools.sao = bits.sao() != 0;
            // (2 is for "it has to".)
            tools.transform_skip = bits.transform_skip() != 0;
        }
        if let Some(value) = video.offers(way, VAConfigAttribEncHEVCBlockSizes) {
            // SAFETY: as above.
            let bits = unsafe { VAConfigAttribValEncHEVCBlockSizes { value }.bits };
            tools.block = 8 << bits.log2_max_coding_tree_block_size_minus3().clamp(1, 3);
        }
        tools
    }
}

impl Encoder {
    pub fn new(source: &Source, cfg: &EncoderConfig) -> Result<Self> {
        let gpu = &source.gpu;
        let video = &gpu.video;
        let way = way(gpu).context("the GPU doesn't encode HEVC")?;
        let modes = video.offers(way, VAConfigAttribRateControl).unwrap_or(0);
        let (rate, mode) = Rate::best(gpu, modes)?;
        // Intel's fastest is the last one, and AMD's the first, which is what it uses anyway.
        let speed = video.offers(way, VAConfigAttribEncQualityRange);
        let speed = speed.filter(|_| gpu.is_intel);
        let headers = VA_ENC_PACKED_HEADER_SEQUENCE | VA_ENC_PACKED_HEADER_SLICE;
        let known = video.offers(way, VAConfigAttribEncPackedHeaders);
        let known = known.unwrap_or(0);
        ensure!(
            known & headers == headers,
            "the GPU makes streams of its own"
        );

        let tools = Tools::of(video, way);
        // Some of Intel's take no pictures that are predicted from one other: then it's from the
        // same one twice.
        let from = video.offers(way, VAConfigAttribPredictionDirection);
        let twice = from.is_some_and(|from| from & VA_PREDICTION_DIRECTION_BI_NOT_EMPTY != 0);
        let size = source.size;
        let coded = (
            size.0.next_multiple_of(ALIGNED.0),
            size.1.next_multiple_of(ALIGNED.1),
        );
        let fps = cfg.fps.max(1);
        let stream = Stream {
            coded,
            size,
            level: Stream::level_for(coded, fps, cfg.bitrate),
            kept: references_kept(coded.0, coded.1),
            block: tools.block,
            amp: tools.amp,
            sao: tools.sao,
            transform_skip: tools.transform_skip,
            changes_qp: true,
            twice,
        };

        let hint = VA_SURFACE_ATTRIB_USAGE_HINT_ENCODER;
        let places = video.surfaces(coded, stream.kept as usize + 1, hint)?;
        let input = video.surfaces(coded, 1, hint)?;
        let input = input.into_iter().next().context("there's no surface")?;
        let attributes = [
            (VAConfigAttribRTFormat, VA_RT_FORMAT_YUV420),
            (VAConfigAttribRateControl, mode),
            (VAConfigAttribEncPackedHeaders, headers),
        ];
        let session = Session::new(video, way, &attributes, coded, &places)?;
        // As much as pictures have uncompressed, which none gets anywhere near.
        let room = (coded.0 * coded.1 * 3 / 2) as usize + (1 << 16);
        let converter = Converter::new(&gpu.display)?;
        let output = converter.output(&input)?;
        info!(
            encoder = gpu.name,
            ?size,
            fps,
            bitrate = cfg.bitrate,
            ?rate,
            kept = stream.kept,
            twice,
            "encoding HEVC with VA-API"
        );
        Ok(Self {
            gpu: gpu.clone(),
            converter,
            input: (input, output),
            places: places
                .into_iter()
                .map(|surface| Place {
                    surface,
                    kept: None,
                })
                .collect(),
            coded: session.room(VAEncCodedBufferType, room)?,
            session,
            rate,
            speed,
            fps,
            bitrate: cfg.bitrate,
            changed: true,
            force_keyframe: true,
            order: 0,
            qp: 0,
            references: References::new(stream.kept),
            stream,
        })
    }

    pub fn room(&self) -> u64 {
        u64::from(self.stream.size.0) * u64::from(self.stream.size.1)
    }

    pub fn fits(&self, source: &Source) -> bool {
        self.stream.size == source.size && self.gpu == source.gpu
    }

    pub fn rest(&mut self) -> Result<()> {
        self.converter.rest()
    }

    pub fn reuse(&mut self, source: &Source, cfg: &EncoderConfig) -> Result<()> {
        ensure!(self.fits(source), "it's another size");
        self.fps = cfg.fps.max(1);
        self.bitrate = cfg.bitrate;
        self.stream.level = Stream::level_for(self.stream.coded, self.fps, cfg.bitrate);
        self.changed = true;
        self.force_keyframe = true;
        Ok(())
    }

    pub fn frame_time(&self) -> Duration {
        Duration::from_secs(1) / self.fps
    }

    /// Whether a picture that had so many bits per pixel by now is good.
    pub fn is_good(&self, spent: f64) -> bool {
        spent >= GOOD || (1..=GOOD_QP).contains(&self.qp)
    }

    pub fn set_bitrate(&mut self, bitrate: u32, max: u32) {
        let small = bitrate > self.bitrate
            && bitrate < max
            && bitrate - self.bitrate < self.bitrate / LEAST_RISE;
        if bitrate != self.bitrate && !small {
            self.bitrate = bitrate;
            self.changed = true;
        }
    }

    pub const fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn invalidate(&mut self, first: u32, last: u32) -> Result<bool> {
        let Some(damaged) = self.references.lose(first, last) else {
            return Ok(false);
        };
        for place in &mut self.places {
            place.kept.take_if(|(id, _)| damaged.contains(id));
        }
        Ok(true)
    }

    pub fn encode(&mut self, texture: &Texture, out: &mut impl Out, id: u32) -> Result<Option<u8>> {
        self.converter
            .convert(texture, &self.input.1, self.stream.size)?;

        // Without anything to predict from, it's one too.
        let base = self
            .places
            .iter()
            .filter_map(|place| place.kept)
            .max_by_key(|kept| kept.1);
        let is_key = self.force_keyframe || base.is_none();
        if is_key {
            self.places.iter_mut().for_each(|place| place.kept = None);
            self.order = 0;
        }
        let depth = if is_key { 0 } else { self.references.depth(id) };
        // The place for this one: a free one, or the oldest's.
        let oldest = |place: &&mut Place| place.kept.map(|kept| kept.1);
        let place = self.places.iter_mut().min_by_key(oldest);
        place.context("there's no place for the picture")?.kept = None;
        let buffers = self.describe(is_key)?;
        let input = &self.input.0;
        self.session
            .run(input, &buffers.iter().collect::<Vec<_>>())?;
        input.wait().context("encoding")?;

        let frame = out.frame();
        let mut flaws = 0;
        self.coded.read_coded(|part, status| {
            frame.extend_from_slice(part);
            flaws |= status;
        })?;
        if frame.is_empty() {
            debug!(id, flaws, "the encoder left out a picture");
            // It may have been needed.
            self.force_keyframe |= is_key;
            return Ok(None);
        }
        let too_large = VA_CODED_BUF_STATUS_SLICE_OVERFLOW_MASK | VA_CODED_BUF_STATUS_BAD_BITSTREAM;
        ensure!(flaws & too_large == 0, "the encoder failed ({flaws:#x})");
        if let Some(place) = self.places.iter_mut().find(|place| place.kept.is_none()) {
            place.kept = Some((id, self.order));
        }
        self.qp = flaws & VA_CODED_BUF_STATUS_PICTURE_AVE_QP_MASK;
        self.references.encoded(id, is_key);
        self.order += 1;
        self.force_keyframe = false;
        Ok(Some(depth))
    }

    /// What the encoder is told of the next picture. It goes to the first place that's free.
    fn describe(&mut self, is_key: bool) -> Result<Vec<Buffer>> {
        let (session, stream) = (&self.session, &self.stream);
        let mut kept: Vec<_> = (self.places.iter())
            .filter_map(|place| Some((place.kept?.1, place.surface.id)))
            .collect();
        kept.sort_by_key(|(order, _)| std::cmp::Reverse(*order));
        let picture = |(order, id): (u32, VASurfaceID), flags| VAPictureHEVC {
            picture_id: id,
            pic_order_cnt: order as i32,
            flags,
            ..Default::default()
        };
        let current = self.places.iter().find(|place| place.kept.is_none());
        let current = current.context("there's no place for the picture")?;

        let mut buffers = Vec::with_capacity(12);
        if is_key {
            buffers.push(session.buffer(VAEncSequenceParameterBufferType, &self.sequence())?);
            if let Some(quality_level) = self.speed {
                let level = VAEncMiscParameterBufferQualityLevel {
                    quality_level,
                    ..Default::default()
                };
                buffers.push(session.misc(VAEncMiscParameterTypeQualityLevel, &level)?);
            }
        }
        // (In this order: AMD's forgets the buffer's size with a new bitrate.)
        if is_key || self.changed {
            self.describe_rate(&mut buffers)?;
            self.changed = false;
        }
        if is_key {
            packed(
                session,
                VAEncPackedHeaderSequence,
                &stream.parameters(),
                &mut buffers,
            )?;
        }

        let mut fields = _VAEncPictureParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        fields.set_idr_pic_flag(is_key.into());
        fields.set_coding_type(match (is_key, stream.twice) {
            (true, _) => 1,
            (_, false) => 2,
            (_, true) => 3,
        });
        fields.set_reference_pic_flag(1);
        fields.set_transform_skip_enabled_flag(stream.transform_skip.into());
        fields.set_cu_qp_delta_enabled_flag(stream.changes_qp.into());
        fields.set_pps_loop_filter_across_slices_enabled_flag(1);
        fields.set_screen_content_flag(1);
        let mut references = [NO_PICTURE; 15];
        for (to, from) in references.iter_mut().zip(&kept) {
            *to = picture(*from, VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE);
        }
        let about = VAEncPictureParameterBufferHEVC {
            decoded_curr_pic: picture((self.order, current.surface.id), 0),
            reference_frames: references,
            coded_buf: self.coded.id,
            collocated_ref_pic_index: 0xff,
            pic_init_qp: INIT_QP,
            nal_unit_type: if is_key {
                crate::hevc::nal::IDR_W_RADL
            } else {
                1
            },
            pic_fields: _VAEncPictureParameterBufferHEVC__bindgen_ty_1 { bits: fields },
            ..Default::default()
        };
        buffers.push(session.buffer(VAEncPictureParameterBufferType, &about)?);

        let orders: Vec<_> = kept.iter().map(|(order, _)| *order).collect();
        let base = orders.first().copied().unwrap_or(0);
        let header = stream.slice(self.order, &orders, base);
        packed(session, VAEncPackedHeaderSlice, &header, &mut buffers)?;

        let mut fields = _VAEncSliceParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        fields.set_last_slice_of_pic_flag(1);
        fields.set_slice_sao_luma_flag(stream.sao.into());
        fields.set_slice_sao_chroma_flag(stream.sao.into());
        fields.set_slice_loop_filter_across_slices_enabled_flag(1);
        let mut from = [NO_PICTURE; 15];
        if let Some(base) = kept.first() {
            from[0] = picture(*base, VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE);
        }
        let (across, down) = stream.blocks();
        let slice = VAEncSliceParameterBufferHEVC {
            num_ctu_in_slice: across * down,
            slice_type: match (is_key, stream.twice) {
                (true, _) => 2,
                (_, true) => 0,
                (_, false) => 1,
            },
            ref_pic_list0: from,
            ref_pic_list1: if stream.twice { from } else { [NO_PICTURE; 15] },
            max_num_merge_cand: MERGE_CANDIDATES,
            slice_fields: _VAEncSliceParameterBufferHEVC__bindgen_ty_1 { bits: fields },
            ..Default::default()
        };
        buffers.push(session.buffer(VAEncSliceParameterBufferType, &slice)?);
        Ok(buffers)
    }

    /// What all pictures have in common.
    fn sequence(&self) -> VAEncSequenceParameterBufferHEVC {
        /// More pictures than there ever are between keyframes, as far as the encoder has to know.
        const FAR: u32 = 1 << 15;
        let stream = &self.stream;
        let mut fields = _VAEncSequenceParameterBufferHEVC__bindgen_ty_1__bindgen_ty_1::default();
        fields.set_chroma_format_idc(1);
        fields.set_amp_enabled_flag(stream.amp.into());
        fields.set_sample_adaptive_offset_enabled_flag(stream.sao.into());
        fields.set_low_delay_seq(1);
        VAEncSequenceParameterBufferHEVC {
            general_profile_idc: 1,
            general_level_idc: stream.level,
            intra_period: FAR,
            intra_idr_period: FAR,
            ip_period: 1,
            bits_per_second: self.bitrate,
            pic_width_in_luma_samples: stream.coded.0 as u16,
            pic_height_in_luma_samples: stream.coded.1 as u16,
            seq_fields: _VAEncSequenceParameterBufferHEVC__bindgen_ty_1 { bits: fields },
            log2_diff_max_min_luma_coding_block_size: (stream.block.ilog2() - 3) as u8,
            log2_diff_max_min_transform_block_size: (stream.largest_transform() - 2) as u8,
            max_transform_hierarchy_depth_inter: stream.depth() as u8,
            max_transform_hierarchy_depth_intra: stream.depth() as u8,
            ..Default::default()
        }
    }

    /// How much it may spend.
    fn describe_rate(&self, buffers: &mut Vec<Buffer>) -> Result<()> {
        let session = &self.session;
        let mut flags = _VAEncMiscParameterRateControl__bindgen_ty_1__bindgen_ty_1::default();
        // Nothing is filled up, or left out.
        flags.set_disable_bit_stuffing(1);
        flags.set_disable_frame_skip(1);
        let rate = VAEncMiscParameterRateControl {
            bits_per_second: self.bitrate,
            target_percentage: 100,
            window_size: 1000,
            initial_qp: 0,
            min_qp: FINEST_QP,
            max_qp: 51,
            // (Only for [`Rate::Quality`], which has to have one.)
            quality_factor: FINEST_QP,
            rc_flags: _VAEncMiscParameterRateControl__bindgen_ty_1 { bits: flags },
            ..Default::default()
        };
        buffers.push(session.misc(VAEncMiscParameterTypeRateControl, &rate)?);
        let size = buffer(
            self.stream.size,
            self.bitrate / self.fps * self.rate.buffered(),
        );
        let room = VAEncMiscParameterHRD {
            initial_buffer_fullness: size,
            buffer_size: size,
            ..Default::default()
        };
        buffers.push(session.misc(VAEncMiscParameterTypeHRD, &room)?);
        let speed = VAEncMiscParameterFrameRate {
            framerate: self.fps | 1 << 16,
            ..Default::default()
        };
        buffers.push(session.misc(VAEncMiscParameterTypeFrameRate, &speed)?);
        Ok(())
    }
}

/// A header, and what it is.
fn packed(
    session: &Session,
    kind: VAEncPackedHeaderType,
    header: &[u8],
    buffers: &mut Vec<Buffer>,
) -> Result<()> {
    let about = VAEncPackedHeaderParameterBuffer {
        type_: kind,
        bit_length: header.len() as u32 * 8,
        has_emulation_bytes: 1,
        ..Default::default()
    };
    buffers.push(session.buffer(VAEncPackedHeaderParameterBufferType, &about)?);
    buffers.push(session.buffer_of(VAEncPackedHeaderDataBufferType, header)?);
    Ok(())
}

/// How many bits a picture may take at once, if the bitrate leaves so many.
fn buffer((width, height): (u32, u32), left: u32) -> u32 {
    /// One bit for so many pixels, at least: the coarsest keyframe takes up to three times that.
    const PIXELS: u32 = 8;
    left.max(width * height / PIXELS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hevc::{Pps, Sets, Slice, Sps, Start, nal, units},
        testing::{self, Scene},
    };

    /// AMD's driver writes headers of its own, made of what it reads in these.
    #[test]
    fn headers_say_what_was_meant() {
        for gpu in testing::gpus() {
            for size in [(1920, 1080), (1282, 718)] {
                let mut scene = Scene::new(&gpu, size);
                let source = Source {
                    gpu: gpu.clone(),
                    texture: scene.texture.clone(),
                    size,
                };
                let cfg = EncoderConfig {
                    bitrate: 10_000_000,
                    fps: 60,
                };
                let Ok(mut encoder) = Encoder::new(&source, &cfg) else {
                    continue; // it only decodes
                };
                let (mut meant, mut said) = (Sets::default(), Sets::default());
                for id in 0..40 {
                    // Some get lost now and then, and once, all that's kept.
                    match id {
                        12 => assert!(encoder.invalidate(9, 11).unwrap()),
                        20 => assert!(encoder.invalidate(18, 19).unwrap()),
                        30 => encoder.request_keyframe(),
                        _ => {}
                    }
                    let mut kept: Vec<_> = (encoder.places.iter())
                        .filter_map(|place| Some(place.kept?.1))
                        .collect();
                    kept.sort_unstable_by(|a, b| b.cmp(a));
                    kept.truncate(encoder.places.len() - 1); // (it needs a place itself)
                    let is_key = id % 30 == 0;
                    let order = if is_key { 0 } else { encoder.order };
                    if is_key {
                        kept.clear();
                    }
                    let base = kept.first().copied().unwrap_or(0);
                    let slice = encoder.stream.slice(order, &kept, base);
                    let what = format!("{}, {size:?}, picture {id}", gpu.name);

                    scene.draw(id);
                    let mut data = Vec::new();
                    encoder.encode(&scene.texture, &mut data, id).unwrap();
                    let mut read = |sets: &mut Sets, data: &[u8]| {
                        let units: Vec<_> = units(data).collect();
                        units.iter().for_each(|unit| sets.take(unit).unwrap());
                        let unit = units.last().unwrap();
                        assert_eq!(
                            crate::hevc::kind(unit),
                            if is_key { nal::IDR_W_RADL } else { 1 }
                        );
                        let start = Start::read(unit, sets).unwrap().unwrap();
                        let slice = Slice::read(unit, &start, None).unwrap();
                        // What's up to the encoder, and told by what it writes:
                        let slice = Slice {
                            qp_delta: 0,
                            sao_luma: false,
                            sao_chroma: false,
                            data_at: 0,
                            left_out: 0,
                            ..slice
                        };
                        let sps = Sps {
                            max_transform_depth_inter: 0,
                            max_transform_depth_intra: 0,
                            ..start.sps.clone()
                        };
                        let pps = Pps {
                            dependent_slices: false,
                            ..start.pps.clone()
                        };
                        let start = Start {
                            sps: &sps,
                            pps: &pps,
                            ..start
                        };
                        (format!("{start:#?}"), slice)
                    };
                    let parameters = if is_key {
                        encoder.stream.parameters()
                    } else {
                        vec![]
                    };
                    // (Something has to come after it.)
                    let meant = read(&mut meant, &[parameters, slice, vec![0xff]].concat());
                    let said = read(&mut said, &data);
                    let differences: Vec<_> = (meant.0.lines().zip(said.0.lines()))
                        .filter(|(meant, said)| meant != said)
                        .collect();
                    assert!(differences.is_empty(), "{what}: {differences:#?}");
                    assert_eq!(meant, said, "{what}");
                }
            }
        }
    }
}
