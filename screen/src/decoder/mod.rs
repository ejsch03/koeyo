//! Decodes HEVC on the GPU, with what every driver offers to Windows (DXVA): no codec has to be
//! installed for it.

mod dxva;

use crate::{
    gpu::{Gpu, texture_desc},
    hevc::{self, Order, Sets, Start, nal},
};
use anyhow::{Context as _, Result, bail, ensure};
use std::{mem, slice, thread, time::Duration};
use windows::{
    Win32::Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_NV12},
    core::{HRESULT, Interface},
};

pub use hevc::Color;

/// Decoders want pictures in blocks of this size.
const BLOCK: u32 = 128;

/// What says that the GPU is still busy.
const E_PENDING: HRESULT = HRESULT(0x8000_000a_u32.cast_signed());

/// How long the GPU may be too busy to begin.
const PATIENCE: Duration = Duration::from_millis(200);

/// A decoded picture.
pub struct Picture<'a> {
    /// `NV12`, at least as large as the picture. It stays as it is until the next one.
    pub texture: &'a ID3D11Texture2D,
    /// What to see of it, from the top left.
    pub size: (u32, u32),
    pub color: Color,
}

/// Decodes one stream. It shows each picture as it's decoded, so it takes streams that have
/// them in order.
pub struct Decoder {
    gpu: Gpu,
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    sets: Sets,
    order: Order,
    session: Option<Session>,
    /// How many pictures there were. Drivers want to be told.
    count: u32,
}

/// What's made for pictures of one size.
struct Session {
    decoder: ID3D11VideoDecoder,
    /// Where it decodes to.
    places: Vec<Place>,
    /// The picture, for others to read.
    shown: ID3D11Texture2D,
    coded: (u32, u32),
}

/// One picture that the decoder keeps.
struct Place {
    texture: ID3D11Texture2D,
    view: ID3D11VideoDecoderOutputView,
    /// Its order, if it may still be predicted from.
    kept: Option<i32>,
}

impl Decoder {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        let device: ID3D11VideoDevice = gpu.device.cast().context("the GPU can't do video")?;
        let supported = unsafe {
            device.CheckVideoDecoderFormat(&D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, DXGI_FORMAT_NV12)
        };
        let supported = supported.is_ok_and(|supported| supported.as_bool());
        ensure!(supported, "the GPU can't decode HEVC");
        Ok(Self {
            gpu: gpu.clone(),
            device,
            context: gpu.context.cast()?,
            sets: Sets::default(),
            order: Order::default(),
            session: None,
            count: 0,
        })
    }

    /// Decodes a picture, all of it. The GPU may still be at it when this returns: what's drawn
    /// with the picture waits for that.
    pub fn decode(&mut self, data: &[u8]) -> Result<Picture<'_>> {
        let mut slices = Vec::new();
        for unit in hevc::units(data) {
            self.sets.take(unit)?;
            if nal::SLICES.contains(&hevc::kind(unit)) {
                slices.push(unit);
            }
        }
        let first = slices.first().context("there's no picture")?;
        let start = Start::read(first, &self.sets)?.context("the picture has no start")?;
        let order = self.order.count(&start);
        if !self.session.as_ref().is_some_and(|s| s.fits(&start)) {
            ensure!(start.irap, "there's nothing to start from");
            self.session = None; // (it needs much memory)
        }
        let session = match &mut self.session {
            Some(session) => session,
            none => none.insert(Session::new(&self.gpu, &self.device, &start)?),
        };
        self.count = self.count.wrapping_add(1).max(1);
        session.decode(&self.context, &start, order, &slices, self.count)?;
        Ok(Picture {
            texture: &session.shown,
            size: start.sps.size,
            color: start.sps.color,
        })
    }
}

impl Session {
    fn fits(&self, start: &Start) -> bool {
        let needed = usize::from(start.sps.max_dec_pic_buffering_minus1) + 2;
        self.coded == start.sps.coded && self.places.len() >= needed
    }

    fn new(gpu: &Gpu, device: &ID3D11VideoDevice, start: &Start) -> Result<Self> {
        let (width, height) = start.sps.coded;
        let desc = D3D11_VIDEO_DECODER_DESC {
            Guid: D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
            SampleWidth: width,
            SampleHeight: height,
            OutputFormat: DXGI_FORMAT_NV12,
        };
        let decoder = unsafe {
            let count = device.GetVideoDecoderConfigCount(&desc)?;
            let configs = (0..count).map(|i| {
                let mut config = D3D11_VIDEO_DECODER_CONFIG::default();
                device.GetVideoDecoderConfig(&desc, i, &mut config)?;
                anyhow::Ok(config)
            });
            let configs = configs.collect::<Result<Vec<_>>>()?;
            // It reads the slices' headers by itself.
            let config = configs.iter().find(|config| config.ConfigBitstreamRaw == 1);
            let config = config.context("the GPU can't decode such pictures")?;
            device
                .CreateVideoDecoder(&desc, config)
                .context("opening the decoder")?
        };

        let mut place = texture_desc(
            DXGI_FORMAT_NV12,
            (
                width.next_multiple_of(BLOCK),
                height.next_multiple_of(BLOCK),
            ),
            D3D11_BIND_DECODER.0 as u32,
        );
        place.ArraySize = u32::from(start.sps.max_dec_pic_buffering_minus1) + 2;
        let texture = gpu.texture_for(&place, None)?;
        let places = (0..place.ArraySize).map(|i| {
            let desc = D3D11_VIDEO_DECODER_OUTPUT_VIEW_DESC {
                DecodeProfile: D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
                ViewDimension: D3D11_VDOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_DECODER_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VDOV { ArraySlice: i },
                },
            };
            let mut view = None;
            unsafe { device.CreateVideoDecoderOutputView(&texture, &desc, Some(&mut view))? };
            Ok(Place {
                texture: texture.clone(),
                view: view.context("the decoder has no output")?,
                kept: None,
            })
        });
        let places = places.collect::<Result<_>>()?;
        // (Shaders can't read what some drivers decode to.)
        let shown = texture_desc(
            DXGI_FORMAT_NV12,
            (place.Width, place.Height),
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
        );
        Ok(Self {
            decoder,
            places,
            shown: gpu.texture_for(&shown, None)?,
            coded: start.sps.coded,
        })
    }

    fn decode(
        &mut self,
        context: &ID3D11VideoContext,
        start: &Start,
        order: i32,
        slices: &[&[u8]],
        count: u32,
    ) -> Result<()> {
        let references = self.refer(start, order)?;
        let place = self.places.iter().position(|place| place.kept.is_none());
        let place = place.context("there's no place for the picture")?;
        let kept: Vec<_> = (self.places.iter().enumerate())
            .filter_map(|(i, place)| Some((i as u8, place.kept?)))
            .collect();
        let picture = dxva::PicParams::new(start, (place as u8, order), &kept, &references, count);

        self.begin(context, place)?;
        let filled = self.fill(context, &picture, slices);
        unsafe { context.DecoderEndFrame(&self.decoder)? };
        filled?;
        self.places[place].kept = Some(order);
        unsafe {
            let d3d: ID3D11DeviceContext = context.cast()?;
            let all = D3D11_BOX {
                right: self.coded.0.next_multiple_of(2),
                bottom: self.coded.1.next_multiple_of(2),
                back: 1,
                ..Default::default()
            };
            let from = &self.places[place].texture;
            d3d.CopySubresourceRegion(&self.shown, 0, 0, 0, 0, from, place as u32, Some(&all));
        }
        Ok(())
    }

    /// Finds the pictures that this one refers to, and lets go of those that it doesn't: none
    /// later does either.
    fn refer(&mut self, start: &Start, order: i32) -> Result<dxva::References> {
        let mut references = dxva::References::default();
        let mut needed = vec![false; self.places.len()];
        if start.idr {
            self.places.iter_mut().for_each(|place| place.kept = None);
            return Ok(references);
        }
        let cycle = 1 << start.sps.log2_max_poc_lsb;
        let mut find = |order: i32, whole: bool| {
            let place = self.places.iter().position(|place| {
                let kept = place.kept;
                kept.is_some_and(|kept| match whole {
                    true => kept == order,
                    false => kept.rem_euclid(cycle) == order,
                })
            });
            if let Some(place) = place {
                needed[place] = true;
            }
            place.map(|place| place as u8)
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

    fn begin(&self, context: &ID3D11VideoContext, place: usize) -> Result<()> {
        let view = &self.places[place].view;
        let mut waited = Duration::ZERO;
        loop {
            match unsafe { context.DecoderBeginFrame(&self.decoder, view, 0, None) } {
                Err(e) if e.code() == E_PENDING && waited < PATIENCE => {
                    let wait = Duration::from_millis(1);
                    thread::sleep(wait);
                    waited += wait;
                }
                result => return result.context("beginning to decode"),
            }
        }
    }

    /// Hands over what's to be decoded, between beginning and ending it.
    fn fill(
        &self,
        context: &ID3D11VideoContext,
        picture: &dxva::PicParams,
        slices: &[&[u8]],
    ) -> Result<()> {
        // SAFETY: it's as it's laid out in memory.
        let picture = unsafe {
            slice::from_raw_parts(
                (&raw const *picture).cast::<u8>(),
                mem::size_of_val(picture),
            )
        };
        let params = D3D11_VIDEO_DECODER_BUFFER_PICTURE_PARAMETERS;
        self.put(context, params, |buffer| {
            buffer
                .get_mut(..picture.len())
                .context("there's no room for parameters")?
                .copy_from_slice(picture);
            Ok(picture.len())
        })?;

        let mut control = Vec::new();
        let stream = D3D11_VIDEO_DECODER_BUFFER_BITSTREAM;
        let streamed = self.put(context, stream, |buffer| {
            let mut at = 0;
            for slice in slices {
                let end = at + dxva::MARK.len() + slice.len();
                let Some(room) = buffer.get_mut(at..end) else {
                    bail!("the picture is too large");
                };
                let (mark, rest) = room.split_at_mut(dxva::MARK.len());
                mark.copy_from_slice(&dxva::MARK);
                rest.copy_from_slice(slice);
                control.push(dxva::Slice::new(at, end - at));
                at = end;
            }
            // Some want it filled up.
            let end = at.next_multiple_of(128).min(buffer.len());
            buffer[at..end].fill(0);
            if let Some(last) = control.last_mut() {
                last.add(end - at);
            }
            Ok(end)
        })?;

        let sliced = mem::size_of_val(&control[..]);
        // SAFETY: as above.
        let control = unsafe { slice::from_raw_parts(control.as_ptr().cast::<u8>(), sliced) };
        let slices = D3D11_VIDEO_DECODER_BUFFER_SLICE_CONTROL;
        self.put(context, slices, |buffer| {
            buffer
                .get_mut(..sliced)
                .context("there are too many slices")?
                .copy_from_slice(control);
            Ok(sliced)
        })?;

        let sizes = [
            (params, picture.len()),
            (stream, streamed),
            (slices, sliced),
        ];
        let buffers = sizes.map(|(kind, size)| D3D11_VIDEO_DECODER_BUFFER_DESC {
            BufferType: kind,
            DataSize: size as u32,
            ..Default::default()
        });
        unsafe { context.SubmitDecoderBuffers(&self.decoder, &buffers) }.context("decoding")
    }

    /// Fills one of the decoder's buffers. `fill` returns how much of it.
    fn put(
        &self,
        context: &ID3D11VideoContext,
        kind: D3D11_VIDEO_DECODER_BUFFER_TYPE,
        fill: impl FnOnce(&mut [u8]) -> Result<usize>,
    ) -> Result<usize> {
        let (mut size, mut buffer) = (0, std::ptr::null_mut());
        unsafe {
            context
                .GetDecoderBuffer(&self.decoder, kind, &mut size, &mut buffer)
                .context("the decoder takes nothing")?;
            // SAFETY: that much is ours until it's released.
            let filled = fill(slice::from_raw_parts_mut(buffer.cast(), size as usize));
            context.ReleaseDecoderBuffer(&self.decoder, kind)?;
            filled
        }
    }
}

#[cfg(test)]
mod tests;
