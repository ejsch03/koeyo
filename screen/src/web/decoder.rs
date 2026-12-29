//! The browser's own decoder for videos (WebCodecs), which has the GPU do it.

use super::said;
use crate::hevc::{self, nal};
use anyhow::{Context as _, Result, ensure};
use js_sys::Uint8Array;
use koeyo_common::video::Frame;
use std::fmt::Write as _;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    CodecState, EncodedVideoChunk, EncodedVideoChunkInit, EncodedVideoChunkType, VideoDecoder,
    VideoDecoderConfig, VideoDecoderInit, VideoDecoderSupport, VideoFrame,
};

/// What a browser has to know of a stream to decode it.
#[derive(Debug, PartialEq, Eq)]
pub struct Stream {
    /// What browsers call the kind that it is. (See annex E of ISO/IEC 14496-15.)
    pub codec: String,
    /// How large its pictures are. (It's in the stream too, but some browsers take a guess that
    /// they stick to, and cut pictures off that are larger.)
    size: (u32, u32),
}

/// Decodes one stream, picture by picture.
pub struct Decoder {
    decoder: VideoDecoder,
    stream: Stream,
    /// The time that the last picture has, in microseconds. No two have the same.
    last: u64,
    _shows: Closure<dyn FnMut(VideoFrame)>,
    _fails: Closure<dyn FnMut(JsValue)>,
}

impl Decoder {
    /// One for this stream. Pictures go to `shows`, which has to close them, and why
    /// there aren't any more to `fails`.
    pub fn new(
        stream: Stream,
        shows: impl FnMut(VideoFrame) + 'static,
        mut fails: impl FnMut(String) + 'static,
    ) -> Result<Self> {
        let shows = Closure::<dyn FnMut(VideoFrame)>::new(shows);
        let fails = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            fails(said(&e).to_string());
        });
        let init = VideoDecoderInit::new(
            fails.as_ref().unchecked_ref(),
            shows.as_ref().unchecked_ref(),
        );
        let decoder = VideoDecoder::new(&init).map_err(|e| said(&e))?;
        decoder.configure(&stream.config()).map_err(|e| said(&e))?;
        Ok(Self {
            decoder,
            stream,
            last: 0,
            _shows: shows,
            _fails: fails,
        })
    }

    pub const fn stream(&self) -> &Stream {
        &self.stream
    }

    /// Hands it a picture. Once that's decoded, it has the time that this returns.
    pub fn decode(&mut self, frame: &Frame) -> Result<u64> {
        ensure!(
            self.decoder.state() == CodecState::Configured,
            "the browser's decoder gave up"
        );
        let kind = match frame.keyframe {
            true => EncodedVideoChunkType::Key,
            false => EncodedVideoChunkType::Delta,
        };
        self.last = frame.came.max(self.last + 1);
        let data = Uint8Array::from(&frame.data[..]);
        let chunk = EncodedVideoChunkInit::new(&data, 0, kind);
        chunk.set_timestamp_f64(self.last as f64);
        let chunk = EncodedVideoChunk::new(&chunk).map_err(|e| said(&e))?;
        self.decoder.decode(&chunk).map_err(|e| said(&e))?;
        Ok(self.last)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // (It has closed itself if it failed.)
        if self.decoder.state() != CodecState::Closed {
            let _ = self.decoder.close();
        }
    }
}

impl Stream {
    /// How the browser is to decode it: each picture shows as soon as it can.
    fn config(&self) -> VideoDecoderConfig {
        let config = VideoDecoderConfig::new(&self.codec);
        config.set_optimize_for_latency(true);
        config.set_coded_width(self.size.0);
        config.set_coded_height(self.size.1);
        config
    }

    /// Whether the browser can decode it.
    pub async fn is_supported(&self) -> bool {
        let global = js_sys::global();
        if !js_sys::Reflect::has(&global, &"VideoDecoder".into()).unwrap_or(false) {
            return false;
        }
        let asked = VideoDecoder::is_config_supported(&self.config());
        let answer = JsFuture::from(asked).await.ok();
        let answer = answer.map(JsCast::unchecked_into::<VideoDecoderSupport>);
        answer.is_some_and(|answer| answer.get_supported().unwrap_or(false))
    }

    /// The one that a keyframe starts, which says so in its sequence parameter set.
    pub fn read(keyframe: &[u8]) -> Result<Self> {
        let set = hevc::units(keyframe).find(|unit| hevc::kind(unit) == nal::SPS);
        let set = set.context("it doesn't say what it is")?;
        // (Only if it's anything that koeyo sends.)
        let (_, sps) = hevc::Sps::read(set)?;
        Ok(Self {
            codec: codec(set)?,
            size: sps.size,
        })
    }
}

fn codec(set: &[u8]) -> Result<String> {
    // After the unit's own two bytes and one with other things: the profile's space, tier and
    // number, 32 flags of others that it's compatible with, 48 for what isn't in it, and the
    // level.
    let bytes = hevc::unescaped(&set[2..], 13);
    let &[_, profile, f0, f1, f2, f3, ref limits @ .., level] = &bytes[..] else {
        anyhow::bail!("it's cut off");
    };
    let space = ["", "A", "B", "C"][usize::from(profile >> 6)];
    let tier = if profile >> 5 & 1 == 1 { 'H' } else { 'L' };
    let compatible = u32::from_be_bytes([f0, f1, f2, f3]).reverse_bits();
    let mut codec = format!(
        "hev1.{space}{}.{compatible:X}.{tier}{level}",
        profile & 0x1f
    );
    let used = limits.iter().rposition(|&byte| byte != 0);
    for byte in &limits[..used.map_or(0, |last| last + 1)] {
        let _ = write!(codec, ".{byte:X}");
    }
    Ok(codec)
}
