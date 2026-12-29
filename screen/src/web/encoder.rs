//! The browser's own encoder for videos (WebCodecs), which has the GPU do it.
//!
//! It can't be told what to predict pictures from, so whoever lost one gets a keyframe if neither
//! the server nor the packets for recovery can make up for it.

use super::{capture::Picture, said, watch::context};
pub use crate::kinds::encoder::{EncoderConfig, Out};
use anyhow::{Result, ensure};
use js_sys::{Object, Reflect, Uint8Array};
use koeyo_common::time::{Duration, Instant};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    CodecState, EncodedVideoChunk, EncodedVideoChunkType, HardwareAcceleration, LatencyMode,
    OffscreenCanvas, OffscreenCanvasRenderingContext2d, VideoEncoder, VideoEncoderBitrateMode,
    VideoEncoderConfig, VideoEncoderEncodeOptions, VideoEncoderInit, VideoEncoderSupport,
    VideoFrame, VideoFrameInit,
};

/// HEVC's main profile, at a level that has room for 4K at 60 pictures a second.
const CODEC: &str = "hev1.1.6.L153.B0";

/// As many pictures at once are in the browser's hands, at most.
const MOST_AT_WORK: usize = 3;

/// A new bitrate takes the browser some time, so it's told this often at most...
const SPACING: Duration = Duration::from_millis(300);

/// ...and only if it's this much more, or less.
const MORE: f64 = 1.08;
const LESS: f64 = 0.95;

/// What came of a picture.
pub struct Encoded {
    /// See [`koeyo_common::video::Header::depth`].
    pub depth: u8,
    pub data: Vec<u8>,
}

/// What the browser is done with, and why it gave up, if it did.
#[derive(Default)]
struct Done {
    pictures: VecDeque<Encoded>,
    failed: Option<String>,
}

/// Encodes one stream of HEVC, in one size.
pub struct Encoder {
    encoder: VideoEncoder,
    size: (u32, u32),
    fps: u32,
    /// What the browser was told last, and when.
    bitrate: u32,
    told: Option<Instant>,
    done: Rc<RefCell<Done>>,
    /// Pictures that it's at work on, and whether each is to be a keyframe.
    at_work: VecDeque<bool>,
    wants_keyframe: bool,
    /// The time that the last picture had, in microseconds. No two have the same.
    last: u64,
    epoch: Instant,
    /// What pictures of other sizes are made as large on as they're to be.
    scaler: Option<Scaler>,
    _takes: Closure<dyn FnMut(EncodedVideoChunk)>,
    _fails: Closure<dyn FnMut(JsValue)>,
}

impl Encoder {
    /// Wakes that whenever there's something to [collect](Encoder::collect).
    pub fn new(
        size: (u32, u32),
        cfg: &EncoderConfig,
        wake: impl Fn() + Clone + 'static,
    ) -> Result<Self> {
        let done = Rc::<RefCell<Done>>::default();
        let (takes, fails) = (done.clone(), done.clone());
        let wakes = wake.clone();
        let takes = Closure::<dyn FnMut(EncodedVideoChunk)>::new(move |chunk| {
            takes.borrow_mut().pictures.push_back(read(&chunk));
            wakes();
        });
        let fails = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            fails.borrow_mut().failed = Some(said(&e).to_string());
            wake();
        });
        let init = VideoEncoderInit::new(
            fails.as_ref().unchecked_ref(),
            takes.as_ref().unchecked_ref(),
        );
        let this = Self {
            encoder: VideoEncoder::new(&init).map_err(|e| said(&e))?,
            size,
            fps: cfg.fps,
            bitrate: cfg.bitrate,
            told: None,
            done,
            at_work: VecDeque::new(),
            wants_keyframe: true,
            last: 0,
            epoch: Instant::now(),
            scaler: None,
            _takes: takes,
            _fails: fails,
        };
        this.configure()?;
        Ok(this)
    }

    fn configure(&self) -> Result<()> {
        let config = config(self.size, self.fps, self.bitrate);
        self.encoder.configure(&config).map_err(|e| said(&e))
    }

    /// The time each picture's share of the bitrate is meant for.
    pub fn frame_time(&self) -> Duration {
        Duration::from_secs(1) / self.fps.max(1)
    }

    /// Whether it can take another picture.
    pub fn is_free(&self) -> bool {
        self.at_work.len() < MOST_AT_WORK
    }

    /// Whether one of those it's at work on is to be a keyframe.
    pub fn makes_keyframe(&self) -> bool {
        self.at_work.contains(&true)
    }

    /// Changes the bitrate soon, if that's worth it.
    pub fn set_bitrate(&mut self, bitrate: u32, _max: u32) {
        let share = f64::from(bitrate) / f64::from(self.bitrate.max(1));
        let is_soon = self.told.is_some_and(|told| told.elapsed() < SPACING);
        if (LESS..=MORE).contains(&share) || is_soon {
            return;
        }
        let before = std::mem::replace(&mut self.bitrate, bitrate);
        self.told = Some(Instant::now());
        if let Err(e) = self.configure() {
            tracing::warn!("the bitrate stays as it is: {e:#}");
            self.bitrate = before;
        }
    }

    pub const fn request_keyframe(&mut self) {
        self.wants_keyframe = true;
    }

    /// Whether it could go on without these, which viewers lost: it can't.
    pub const fn invalidate(&mut self, _first: u32, _last: u32) -> Result<bool> {
        Ok(false)
    }

    /// Has a picture encoded.
    pub fn encode(&mut self, picture: &Picture) -> Result<()> {
        ensure!(
            self.encoder.state() == CodecState::Configured,
            "the browser's encoder gave up"
        );
        // It's the same picture at another time: what's encoded twice needs one of its own.
        self.last = (self.epoch.elapsed().as_micros() as u64).max(self.last + 1);
        let init = VideoFrameInit::new();
        init.set_timestamp_f64(self.last as f64);
        let frame = match picture.size() == self.size {
            true => VideoFrame::new_with_video_frame_and_video_frame_init(&picture.0, &init),
            false => {
                let scaler = match self.scaler.take() {
                    Some(scaler) => scaler,
                    None => Scaler::new(self.size)?,
                };
                self.scaler.insert(scaler).scale(picture, &init)
            }
        };
        let frame = frame.map_err(|e| said(&e))?;
        let options = VideoEncoderEncodeOptions::new();
        options.set_key_frame(self.wants_keyframe);
        let encoded = self.encoder.encode_with_options(&frame, &options);
        frame.close();
        encoded.map_err(|e| said(&e))?;
        self.at_work.push_back(self.wants_keyframe);
        self.wants_keyframe = false;
        Ok(())
    }

    /// Takes the next picture that's done.
    pub fn collect(&mut self) -> Result<Option<Encoded>> {
        let mut done = self.done.borrow_mut();
        if let Some(picture) = done.pictures.pop_front() {
            self.at_work.pop_front();
            return Ok(Some(picture));
        }
        match done.failed.take() {
            Some(why) => Err(anyhow::Error::msg(why)),
            None => Ok(None),
        }
    }
}

/// Makes pictures smaller. (Encoders are to do that themselves, but some only encode a corner.)
struct Scaler {
    canvas: OffscreenCanvas,
    context: OffscreenCanvasRenderingContext2d,
}

impl Scaler {
    fn new((width, height): (u32, u32)) -> Result<Self> {
        let canvas = OffscreenCanvas::new(width, height).map_err(|e| said(&e))?;
        let context = context(&canvas)?;
        // (Text is to stay as readable as can be.)
        let _ = Reflect::set(&context, &"imageSmoothingQuality".into(), &"high".into());
        Ok(Self { canvas, context })
    }

    fn scale(&self, picture: &Picture, init: &VideoFrameInit) -> Result<VideoFrame, JsValue> {
        let (width, height) = (self.canvas.width().into(), self.canvas.height().into());
        (self.context)
            .draw_image_with_video_frame_and_dw_and_dh(&picture.0, 0.0, 0.0, width, height)?;
        VideoFrame::new_with_offscreen_canvas_and_video_frame_init(&self.canvas, init)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // (It has closed itself if it failed.)
        if self.encoder.state() != CodecState::Closed {
            let _ = self.encoder.close();
        }
    }
}

fn read(chunk: &EncodedVideoChunk) -> Encoded {
    let bytes = Uint8Array::new_with_length(chunk.byte_length());
    let copied = chunk.copy_to_with_buffer_source(&bytes);
    if let Err(e) = copied {
        tracing::warn!("a picture can't be read: {}", said(&e));
    }
    Encoded {
        // (Each is predicted from the one before it.)
        depth: u8::from(chunk.type_() != EncodedVideoChunkType::Key),
        data: bytes.to_vec(),
    }
}

/// How the browser is to encode it: each picture for itself, as soon as it's there.
fn config(size: (u32, u32), fps: u32, bitrate: u32) -> VideoEncoderConfig {
    let config = VideoEncoderConfig::new(CODEC, size.1, size.0);
    config.set_bitrate_f64(f64::from(bitrate));
    config.set_framerate(f64::from(fps));
    config.set_bitrate_mode(VideoEncoderBitrateMode::Variable);
    config.set_latency_mode(LatencyMode::Realtime);
    config.set_hardware_acceleration(HardwareAcceleration::PreferHardware);
    // As a stream of bytes that has all that's needed to decode it.
    let hevc = Object::new();
    let _ = Reflect::set(&hevc, &"format".into(), &"annexb".into());
    let _ = Reflect::set(&config, &"hevc".into(), &hevc);
    config
}

/// Whether the browser can encode pictures of that size.
pub async fn is_supported(size: (u32, u32), cfg: &EncoderConfig) -> bool {
    let asked = VideoEncoder::is_config_supported(&config(size, cfg.fps, cfg.bitrate));
    let answer = JsFuture::from(asked).await.ok();
    let answer = answer.map(JsCast::unchecked_into::<VideoEncoderSupport>);
    answer.is_some_and(|answer| answer.get_supported().unwrap_or(false))
}
