//! Pictures in messages, and GIFs: fetched once they show, made as large as they show, and
//! moving, if they do.

use anyhow::{Result, bail};
use image::{
    AnimationDecoder, DynamicImage, ImageReader, Limits, RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops::FilterType,
};
use koeyo_common::proto::{Fetch, FileId};
use slint::{Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::{
    collections::HashMap,
    io::Cursor,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::debug;

/// How large pictures in messages show at most, in logical pixels.
pub const MOST_SHOWN: (f32, f32) = (400.0, 300.0);

/// How many pictures of a GIF are kept, and how many bytes of them all: past that, those
/// that came first stop moving.
const MOST_FRAMES: usize = 150;
const MOST_MOVING: usize = 400 << 20;

/// What a GIF waits at least between its pictures, as browsers do.
const SHORTEST_DELAY: Duration = Duration::from_millis(20);
const USUAL_DELAY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    File(FileId),
    Gif(String),
    /// A picture made larger, for the viewer.
    Large(FileId),
}

impl Key {
    fn fetch(&self) -> Fetch {
        match self {
            Key::File(id) | Key::Large(id) => Fetch::File(*id),
            Key::Gif(id) => Fetch::GifPreview(id.clone()),
        }
    }

    /// What may wait for what's fetched.
    fn waiting(fetch: &Fetch) -> Vec<Self> {
        match fetch {
            Fetch::File(id) => vec![Key::File(*id), Key::Large(*id)],
            other => vec![Key::of(other)],
        }
    }

    pub fn of(fetch: &Fetch) -> Self {
        match fetch {
            Fetch::File(id) => Key::File(*id),
            Fetch::GifPreview(id) => Key::Gif(id.clone()),
        }
    }
}

/// What a picture became, on another thread.
pub struct Decoded {
    pub slot: usize,
    pub frames: Vec<(SharedPixelBuffer<Rgba8Pixel>, Duration)>,
}

struct Slot {
    /// Physical pixels it's made for.
    size: (u32, u32),
    frames: Vec<(Image, Duration)>,
    /// Which shows, and until when.
    at: usize,
    until: Instant,
    /// Whether it was asked for, and whether it came.
    asked: bool,
    done: bool,
}

pub struct Media {
    images: Rc<VecModel<Image>>,
    slots: HashMap<Key, usize>,
    state: Vec<Slot>,
    wanted: Vec<Fetch>,
    /// Those that move, as they came.
    moving: Vec<usize>,
    decoded: UnboundedSender<Decoded>,
}

impl Media {
    pub fn new(decoded: UnboundedSender<Decoded>) -> Self {
        Self {
            images: Rc::default(),
            slots: HashMap::new(),
            state: Vec::new(),
            wanted: Vec::new(),
            moving: Vec::new(),
            decoded,
        }
    }

    pub fn images(&self) -> ModelRc<Image> {
        ModelRc::from(self.images.clone())
    }

    /// Where the picture shows, which is fetched if it isn't here yet: `size` is how large it
    /// shows, in physical pixels.
    pub fn slot(&mut self, key: Key, size: (u32, u32)) -> usize {
        if let Some(&slot) = self.slots.get(&key) {
            return slot;
        }
        let slot = self.state.len();
        self.images.push(Image::default());
        self.state.push(Slot {
            size,
            frames: Vec::new(),
            at: 0,
            until: Instant::now(),
            asked: true,
            done: false,
        });
        self.slots.insert(key.clone(), slot);
        self.wanted.push(key.fetch());
        slot
    }

    /// A picture that's chosen to be sent, which shows before it is.
    pub fn local(&mut self, content: Vec<u8>, size: (u32, u32)) -> usize {
        let slot = self.state.len();
        self.images.push(Image::default());
        self.state.push(Slot {
            size,
            frames: Vec::new(),
            at: 0,
            until: Instant::now(),
            asked: false,
            done: false,
        });
        self.decode(slot, content);
        slot
    }

    /// What to ask the server for.
    pub fn wanted(&mut self) -> Vec<Fetch> {
        std::mem::take(&mut self.wanted)
    }

    /// The server sent what was asked for, if it could. Whether it was.
    pub fn arrived(&mut self, fetch: &Fetch, content: Option<Vec<u8>>) -> bool {
        let slots = Key::waiting(fetch).into_iter().filter_map(|key| self.slots.get(&key).copied());
        let waiting: Vec<usize> = slots.filter(|&slot| self.state[slot].asked && !self.state[slot].done).collect();
        for &slot in &waiting {
            self.state[slot].asked = false;
            match &content {
                Some(content) => self.decode(slot, content.clone()),
                None => self.state[slot].done = true,
            }
        }
        !waiting.is_empty()
    }

    fn decode(&self, slot: usize, content: Vec<u8>) {
        let size = self.state[slot].size;
        let out = self.decoded.clone();
        let spawned = thread::Builder::new().name("picture".into()).spawn(move || {
            match decode(&content, size) {
                Ok(frames) => {
                    let _ = out.send(Decoded { slot, frames });
                }
                Err(e) => debug!("a picture can't be shown: {e:#}"),
            }
        });
        if let Err(e) = spawned {
            debug!("can't decode a picture: {e}");
        }
    }

    /// What was decoded shows.
    pub fn decoded(&mut self, decoded: Decoded) {
        let Some(state) = self.state.get_mut(decoded.slot) else {
            return;
        };
        state.frames = decoded
            .frames
            .into_iter()
            .map(|(pixels, delay)| (Image::from_rgba8(pixels), delay))
            .collect();
        state.done = true;
        state.at = 0;
        state.until = Instant::now() + state.frames.first().map_or(Duration::ZERO, |f| f.1);
        if let Some((first, _)) = state.frames.first() {
            self.images.set_row_data(decoded.slot, first.clone());
        }
        if state.frames.len() > 1 {
            self.moving.push(decoded.slot);
            self.keep_within_budget();
        }
    }

    /// The oldest stop moving, while those that move take too much.
    fn keep_within_budget(&mut self) {
        let bytes = |state: &Slot| {
            let (w, h) = state.size;
            state.frames.len() * (w * h * 4) as usize
        };
        let mut total: usize = self.moving.iter().map(|&slot| bytes(&self.state[slot])).sum();
        while total > MOST_MOVING && self.moving.len() > 1 {
            let oldest = self.moving.remove(0);
            let state = &mut self.state[oldest];
            total -= bytes(state);
            state.frames.truncate(1);
            if let Some((first, _)) = state.frames.first() {
                self.images.set_row_data(oldest, first.clone());
            }
        }
    }

    /// Whether anything moves.
    pub fn is_moving(&self) -> bool {
        !self.moving.is_empty()
    }

    /// Shows the next picture of those that move, where it's time.
    pub fn tick(&mut self, now: Instant) {
        for &slot in &self.moving {
            let state = &mut self.state[slot];
            if now < state.until {
                continue;
            }
            state.at = (state.at + 1) % state.frames.len();
            let (image, delay) = &state.frames[state.at];
            // Behind (as after the window was hidden), it goes on from now.
            state.until = (state.until + *delay).max(now);
            self.images.set_row_data(slot, image.clone());
        }
    }

    /// Whether it was decoded.
    #[cfg(test)]
    pub fn is_loaded(&self, key: &Key) -> bool {
        self.slots
            .get(key)
            .is_some_and(|&slot| !self.state[slot].frames.is_empty())
    }
}

/// How large a picture shows, in logical pixels: as it is, or smaller to fit.
pub fn shown_size(width: u32, height: u32, most: (f32, f32)) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (most.0 / w).min(most.1 / h).min(1.0);
    ((w * scale).round().max(16.0), (h * scale).round().max(16.0))
}

/// How large a picture shows in the viewer, in logical pixels: larger than in its message, as
/// large as it is if there's room, and within `room`.
pub fn viewed_size(width: u32, height: u32, room: (f32, f32)) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let (thumb, _) = shown_size(width, height, MOST_SHOWN);
    let grown = (1.5 * thumb / w).max(1.0);
    let scale = (room.0.max(16.0) / w).min(room.1.max(16.0) / h).min(grown);
    ((w * scale).round().max(16.0), (h * scale).round().max(16.0))
}

/// The pictures of a still picture or of a GIF, made `size` large.
fn decode(content: &[u8], size: (u32, u32)) -> Result<Vec<(SharedPixelBuffer<Rgba8Pixel>, Duration)>> {
    let delay = |(numerator, denominator): (u32, u32)| {
        let delay = Duration::from_millis(u64::from(numerator / denominator.max(1)));
        if delay < SHORTEST_DELAY { USUAL_DELAY } else { delay }
    };
    let frames: Vec<(RgbaImage, Duration)> = if content.starts_with(b"GIF8") {
        let decoder = GifDecoder::new(Cursor::new(content))?;
        decoder
            .into_frames()
            .take(MOST_FRAMES)
            .map(|frame| frame.map(|f| (delay(f.delay().numer_denom_ms()), f.into_buffer())))
            .map(|frame| frame.map(|(delay, buffer)| (buffer, delay)))
            .collect::<Result<_, _>>()?
    } else if content.starts_with(b"RIFF") && is_animated_webp(content) {
        let decoder = WebPDecoder::new(Cursor::new(content))?;
        decoder
            .into_frames()
            .take(MOST_FRAMES)
            .map(|frame| frame.map(|f| (f.delay().numer_denom_ms(), f.into_buffer())))
            .map(|frame| frame.map(|(ms, buffer)| (buffer, delay(ms))))
            .collect::<Result<_, _>>()?
    } else {
        let mut reader = ImageReader::new(Cursor::new(content)).with_guessed_format()?;
        let mut limits = Limits::default();
        (limits.max_image_width, limits.max_image_height) = (Some(16_384), Some(16_384));
        limits.max_alloc = Some(512 << 20);
        reader.limits(limits);
        vec![(reader.decode()?.to_rgba8(), Duration::ZERO)]
    };
    if frames.is_empty() {
        bail!("there's nothing in it");
    }
    let (w, h) = (size.0.max(1), size.1.max(1));
    let made = frames.into_iter().map(|(frame, delay)| {
        let frame = cover(frame, w, h);
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(frame.as_raw(), w, h);
        (pixels, delay)
    });
    Ok(made.collect())
}

/// Whether a WebP file has more than one picture.
fn is_animated_webp(content: &[u8]) -> bool {
    // The extended format says so in its flags.
    content.get(12..16) == Some(b"VP8X") && content.get(20).is_some_and(|flags| flags & 0x02 != 0)
}

/// The picture, as large as it shows, cut to fill all of it.
fn cover(picture: RgbaImage, w: u32, h: u32) -> RgbaImage {
    if picture.dimensions() == (w, h) {
        return picture;
    }
    let (pw, ph) = (picture.width() as f32, picture.height() as f32);
    let scale = (w as f32 / pw).max(h as f32 / ph);
    let (sw, sh) = ((pw * scale).ceil() as u32, (ph * scale).ceil() as u32);
    let filter = if scale < 1.0 { FilterType::Triangle } else { FilterType::CatmullRom };
    let scaled = DynamicImage::ImageRgba8(picture).resize_exact(sw.max(w), sh.max(h), filter);
    scaled
        .crop_imm((sw.max(w) - w) / 2, (sh.max(h) - h) / 2, w, h)
        .to_rgba8()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, codecs::gif::GifEncoder};

    fn gif(frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = GifEncoder::new(&mut out);
        for i in 0..frames {
            let shade = (i * 60) as u8;
            let buffer = RgbaImage::from_pixel(40, 20, image::Rgba([shade, 0, 0, 255]));
            let delay = Delay::from_numer_denom_ms(50, 1);
            encoder.encode_frame(Frame::from_parts(buffer, 0, 0, delay)).unwrap();
        }
        drop(encoder);
        out
    }

    #[test]
    fn gifs_keep_moving() {
        let frames = decode(&gif(3), (20, 10)).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!((frames[0].0.width(), frames[0].0.height()), (20, 10));
        assert_eq!(frames[1].1, Duration::from_millis(50));
    }

    #[test]
    fn pictures_fit_where_they_show() {
        assert_eq!(shown_size(800, 600, MOST_SHOWN), (400.0, 300.0));
        assert_eq!(shown_size(100, 50, MOST_SHOWN), (100.0, 50.0));
        assert_eq!(shown_size(4000, 100, MOST_SHOWN), (400.0, 16.0));
        assert_eq!(shown_size(0, 0, MOST_SHOWN), (16.0, 16.0));
    }

    #[test]
    fn viewed_pictures_are_larger() {
        let room = (1000.0, 700.0);
        // Small ones grow; large ones show as large as they are, or as fits.
        assert_eq!(viewed_size(100, 50, room), (150.0, 75.0));
        assert_eq!(viewed_size(800, 600, room), (800.0, 600.0));
        assert_eq!(viewed_size(4000, 3000, room), (933.0, 700.0));
    }

    #[test]
    fn a_larger_one_comes_with_the_same_file() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut media = Media::new(sender);
        media.slot(Key::File(FileId(7)), (20, 10));
        media.wanted();
        assert!(media.arrived(&Fetch::File(FileId(7)), Some(gif(1))));
        media.decoded(receiver.blocking_recv().unwrap());
        let large = media.slot(Key::Large(FileId(7)), (80, 40));
        assert_eq!(media.wanted(), [Fetch::File(FileId(7))]);
        assert!(media.arrived(&Fetch::File(FileId(7)), Some(gif(1))));
        let decoded = receiver.blocking_recv().unwrap();
        assert_eq!((decoded.slot, decoded.frames[0].0.width()), (large, 80));
        // (Once each.)
        assert!(!media.arrived(&Fetch::File(FileId(7)), Some(gif(1))));
    }

    #[test]
    fn slots_are_asked_for_once_and_move() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut media = Media::new(sender);
        let key = Key::File(FileId(7));
        let slot = media.slot(key.clone(), (20, 10));
        assert_eq!(media.slot(key.clone(), (20, 10)), slot);
        assert_eq!(media.wanted(), [Fetch::File(FileId(7))]);
        assert!(media.wanted().is_empty());
        assert!(media.arrived(&Fetch::File(FileId(7)), Some(gif(2))));
        let decoded = receiver.blocking_recv().unwrap();
        media.decoded(decoded);
        assert!(media.is_moving());
        assert!(media.is_loaded(&key));
        let first = media.images.row_data(slot).unwrap();
        media.tick(Instant::now() + Duration::from_secs(1));
        assert_ne!(media.images.row_data(slot).unwrap(), first);
    }
}
