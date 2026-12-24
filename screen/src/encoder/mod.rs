//! The video encoder: NVENC on NVIDIA's GPUs, and Media Foundation's on others. On Linux, it's
//! VA-API's (`../linux/encoder`). All encode HEVC for the least delay, straight from a texture on
//! the GPU.

#[cfg(windows)]
mod mf;
#[cfg(windows)]
mod nvenc;
pub(crate) mod references;

#[cfg(target_os = "linux")]
use crate::linux::encoder as va;
use crate::gpu::{Gpu, Texture};
use anyhow::Result;
use std::time::Duration;

/// What an encoder starts with.
#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    /// In bits per second; [`Encoder::set_bitrate`] changes it later.
    pub bitrate: u32,
    /// How many frames there are per second, at most: each gets such a share of the bitrate.
    pub fps: u32,
}

/// Slices per frame, which decoders can work on in parallel; NVENC can hand each over as
/// it's done (see [`Out::early`]).
pub const SLICES: u32 = 4;

/// Where an encoder puts the frame it encodes.
pub trait Out {
    /// The frame, empty to begin with; the encoder adds to it.
    fn frame(&mut self) -> &mut Vec<u8>;

    /// What [`Out::frame`] has is the start of the frame as it will be, which is predicted
    /// from `depth` frames before: it may go out while the rest is encoded. Called again as
    /// more is there.
    fn early(&mut self, depth: u8) {
        let _ = depth;
    }

    /// What [`Out::early`] offered isn't the start of the frame after all (or it's
    /// predicted otherwise): the frame mustn't reach anyone who got some of that.
    fn spoiled(&mut self) {}
}

/// All at once.
impl Out for Vec<u8> {
    fn frame(&mut self) -> &mut Vec<u8> {
        self
    }
}

/// The bitrate rises by at least one part in this many at a time.
pub const LEAST_RISE: u32 = 50;

/// The smallest picture encoded: NVENC takes none much narrower, and NVIDIA's decoders none that's
/// lower (129 and 144 on an RTX 3070).
pub(crate) const LEAST_SIZE: (u32, u32) = (192, 144);

/// The size of the picture a `width`x`height` frame is encoded in. 4:2:0 video needs even
/// dimensions, so an odd edge row or column is cropped; small windows get a black border.
pub fn picture_size(width: u32, height: u32) -> (u32, u32) {
    (
        (width & !1).max(LEAST_SIZE.0),
        (height & !1).max(LEAST_SIZE.1),
    )
}

/// Reference frames an encoder keeps when it can be told to stop predicting from some: a
/// loss can be repaired as long as a frame older than it is still among them. As many as
/// HEVC level 5.1 allows for the picture size (more would need level 6, which many
/// decoders lack): 15 up to 1080p, which last 250 ms at 60 fps, down to 5 at 4K.
pub fn references_kept(width: u32, height: u32) -> u32 {
    // Level 5.1's maximum luma picture size, and the DPB sizes of HEVC table A.4.2.
    const MAX_LUMA_PS: u64 = 8_912_896;
    let dpb_size = match u64::from(width) * u64::from(height) {
        size if size <= MAX_LUMA_PS / 4 => 16,
        size if size <= MAX_LUMA_PS / 2 => 12,
        size if size <= MAX_LUMA_PS * 3 / 4 => 8,
        _ => 6,
    };
    // The picture being decoded takes a place too.
    dpb_size - 1
}

/// How many textures an encoder keeps ready to read again: as many as pictures come in, in turns
/// (see `capture.rs`), and one more.
pub(crate) const MOST_INPUTS: usize = 4;

/// What an encoder is for.
#[derive(Clone)]
pub struct Source {
    /// The GPU it's on.
    pub gpu: Gpu,
    /// What it reads first (see [`Encoder::encode`]).
    pub texture: Texture,
    pub size: (u32, u32),
}

// SAFETY: any thread may use textures.
unsafe impl Send for Source {}

/// One encoding session of an HEVC stream.
pub enum Encoder {
    #[cfg(windows)]
    Nvenc(Box<nvenc::Encoder>),
    #[cfg(windows)]
    Mf(Box<mf::Encoder>),
    #[cfg(target_os = "linux")]
    Va(Box<va::Encoder>),
}

/// Calls the same on whichever encoder it is.
macro_rules! either {
    ($encoder:expr, $e:ident => $call:expr) => {
        match $encoder {
            #[cfg(windows)]
            Encoder::Nvenc($e) => $call,
            #[cfg(windows)]
            Encoder::Mf($e) => $call,
            #[cfg(target_os = "linux")]
            Encoder::Va($e) => $call,
        }
    };
}

impl Encoder {
    /// Opens a session on the source's GPU. That may take long, and so may closing it: see
    /// [`Encoder::reuse`].
    pub fn new(source: &Source, cfg: &EncoderConfig) -> Result<Self> {
        #[cfg(windows)]
        return match source.gpu.is_nvidia {
            true => Ok(Self::Nvenc(Box::new(nvenc::Encoder::new(source, cfg)?))),
            false => Ok(Self::Mf(Box::new(mf::Encoder::new(source, cfg)?))),
        };
        #[cfg(target_os = "linux")]
        Ok(Self::Va(Box::new(va::Encoder::new(source, cfg)?)))
    }

    /// How large pictures may be, in all.
    pub fn room(&self) -> u64 {
        either!(self, e => e.room())
    }

    /// Whether [`Encoder::reuse`] will do for this.
    pub fn fits(&self, source: &Source) -> bool {
        either!(self, e => e.fits(source))
    }

    /// Lets go of what it read, until it's reused.
    pub fn rest(&mut self) -> Result<()> {
        either!(self, e => e.rest())
    }

    /// Lets go of the picture the last frame was encoded from: call it once that frame was
    /// sent, before the picture is drawn into again (see `nvenc::Encoder::release`).
    pub fn release(&mut self) -> Result<()> {
        match self {
            #[cfg(windows)]
            Self::Nvenc(e) => e.release(),
            // (These read a copy.)
            #[cfg(windows)]
            Self::Mf(_) => Ok(()),
            #[cfg(target_os = "linux")]
            Self::Va(_) => Ok(()),
        }
    }

    /// Encodes something else from now on (on the same device), starting with a keyframe.
    pub fn reuse(&mut self, source: &Source, cfg: &EncoderConfig) -> Result<()> {
        either!(self, e => e.reuse(source, cfg))
    }

    /// The time each frame's share of the bitrate is meant for.
    pub fn frame_time(&self) -> Duration {
        either!(self, e => e.frame_time())
    }

    /// Whether the last frame is good: encoding the same again would add nothing visible. It
    /// had so many bits per pixel, with the same ones before it.
    pub fn is_good(&self, spent: f64) -> bool {
        match self {
            #[cfg(windows)]
            Self::Nvenc(e) => e.is_good(),
            #[cfg(windows)]
            Self::Mf(e) => e.is_good(spent),
            #[cfg(target_os = "linux")]
            Self::Va(e) => e.is_good(spent),
        }
    }

    /// Changes the bitrate from the next frame on, without a keyframe. Keeps the old one
    /// if the GPU can't. `max` is the most it will ever be.
    pub fn set_bitrate(&mut self, bitrate: u32, max: u32) {
        either!(self, e => e.set_bitrate(bitrate, max))
    }

    /// Makes the next frame a keyframe (for a viewer that joins or loses sync).
    pub fn request_keyframe(&mut self) {
        either!(self, e => e.request_keyframe())
    }

    /// Stops predicting from frames `first..=last`, which viewers lost, and from what was
    /// built on them; the next frame is predicted from an older one. Returns whether that
    /// repairs the stream, or it takes a keyframe.
    pub fn invalidate(&mut self, first: u32, last: u32) -> Result<bool> {
        either!(self, e => e.invalidate(first, last))
    }

    /// Encodes what `texture` has now into `out`, as frame `id` (the id the viewer will know
    /// it by). Then [`Encoder::release`].
    ///
    /// The texture is at least as large as the picture, which is in its top left corner. (On
    /// Windows, it's `B8G8R8A8`.) The encoder keeps some that it read, until [`Encoder::rest`].
    ///
    /// Returns how many frames back it's predicted from (0 makes it a keyframe), see
    /// [`Header::depth`](koeyo_common::video::Header::depth), or `None` if the encoder
    /// produced no output.
    pub fn encode(
        &mut self,
        texture: &Texture,
        out: &mut impl Out,
        id: u32,
    ) -> Result<Option<u8>> {
        either!(self, e => e.encode(texture, out, id))
    }
}

#[cfg(test)]
mod tests;
