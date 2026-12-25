//! The newest picture of what's captured, as a texture on the GPU.

use super::gpu::{Gpu, Texture};
use crate::{
    capture::Frame,
    encoder::{Source, picture_size},
};
use anyhow::{Context as _, Result};
use std::sync::Arc;

/// The newest picture, for encoders to read whenever they like, from where the desktop drew it.
pub struct Picture {
    gpu: Gpu,
    content: Option<Content>,
}

struct Content {
    /// Nothing else is drawn there until all let go of it.
    frame: Arc<Frame>,
    /// Its size, which may differ from what's captured (see [`picture_size`]).
    size: (u32, u32),
}

/// A smaller copy of a picture. There's none: each encoder shrinks what it reads.
pub struct Scaled {
    pub size: (u32, u32),
}

impl Picture {
    pub fn new(gpu: &Gpu) -> Self {
        Self {
            gpu: gpu.clone(),
            content: None,
        }
    }

    /// One that's there already.
    #[cfg(test)]
    pub fn of(gpu: &Gpu, texture: Texture, size: (u32, u32)) -> Self {
        let mut picture = Self::new(gpu);
        picture.take(Frame::of(texture, size)).unwrap();
        picture
    }

    /// Its size, once there's one.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.content.as_ref().map(|content| content.size)
    }

    /// Whether pictures of this size are encoded as the last one was.
    pub fn fits(&self, captured: (u32, u32)) -> bool {
        (self.content.as_ref()).is_some_and(|content| content.frame.size == captured)
    }

    /// Takes a new one.
    pub fn take(&mut self, frame: Frame) -> Result<()> {
        self.content = Some(Content {
            size: picture_size(frame.size.0, frame.size.1),
            frame: Arc::new(frame),
        });
        Ok(())
    }

    fn content(&self) -> Result<&Content> {
        self.content.as_ref().context("nothing was captured yet")
    }

    /// Makes a copy of this size.
    pub const fn copy(&self, size: (u32, u32)) -> Result<Scaled> {
        Ok(Scaled { size })
    }

    /// Brings a copy up to date, which it always is.
    pub const fn refresh(&self, _copy: &Scaled) -> Result<()> {
        Ok(())
    }

    /// What was captured: while someone has it, the picture stays as it is, whatever comes next.
    pub fn frame(&self) -> Option<Arc<Frame>> {
        Some(self.content.as_ref()?.frame.clone())
    }

    /// Where the picture is, or a copy of it. That's another texture for each picture.
    pub fn texture(&self, copy: Option<&Scaled>) -> Result<Texture> {
        Ok(Texture {
            scaled: copy.map(|copy| copy.size),
            ..self.content()?.frame.texture.clone()
        })
    }

    /// What it takes an encoder for, of the picture or a copy of it.
    pub fn source(&self, copy: Option<&Scaled>) -> Result<Source> {
        Ok(Source {
            gpu: self.gpu.clone(),
            texture: self.texture(copy)?,
            size: match copy {
                Some(copy) => copy.size,
                None => self.content()?.size,
            },
        })
    }
}
