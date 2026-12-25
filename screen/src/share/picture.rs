//! The newest picture of what's captured, as a texture on the GPU.

pub use crate::scale::Scaled;
use crate::{
    capture::Frame,
    encoder::{Source, picture_size},
    gpu::Gpu,
    scale::{Scaler, readable},
};
use anyhow::{Context as _, Result};
use std::sync::Arc;
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM};

/// There's nothing to encode.
const NOTHING: &str = "nothing was captured yet";

/// The newest picture, for encoders to read whenever they like.
///
/// They read it from where Windows captured it. A copy takes the GPU no time to speak of, but
/// while a game keeps that busy, it has to wait until the game's frame is done, and so would
/// the encoder: next to one at 42 fps, half as many pictures went out, and 20 ms later.
pub struct Picture {
    gpu: Gpu,
    content: Option<Content>,
    /// Makes smaller copies of it, once there's a need for them.
    scaler: Option<Scaler>,
}

struct Content {
    pixels: Pixels,
    /// The size of what's captured, which may differ from the picture's (see
    /// [`picture_size`]).
    captured: (u32, u32),
    size: (u32, u32),
}

enum Pixels {
    /// What Windows captured. Nothing else is drawn there until all let go of it.
    Captured(Arc<Frame>),
    /// A copy of that with a black border, as it's too small.
    Bordered(ID3D11Texture2D),
}

impl Content {
    fn texture(&self) -> &ID3D11Texture2D {
        match &self.pixels {
            Pixels::Captured(frame) => &frame.texture,
            Pixels::Bordered(texture) => texture,
        }
    }
}

impl Picture {
    pub fn new(gpu: &Gpu) -> Self {
        Self {
            gpu: gpu.clone(),
            content: None,
            scaler: None,
        }
    }

    /// One that's there already.
    #[cfg(test)]
    pub fn of(gpu: &Gpu, texture: ID3D11Texture2D, size: (u32, u32)) -> Self {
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
        (self.content.as_ref()).is_some_and(|content| content.captured == captured)
    }

    /// Takes a new one. If it doesn't fit, no encoder may be left that read the old one.
    pub fn take(&mut self, frame: Frame) -> Result<()> {
        let captured = frame.size;
        let size = picture_size(captured.0, captured.1);
        let pixels = match size.0 <= captured.0 && size.1 <= captured.1 {
            true => Pixels::Captured(Arc::new(frame)),
            false => {
                let last = self.content.take().filter(|last| last.captured == captured);
                let bordered = match last.map(|last| last.pixels) {
                    Some(Pixels::Bordered(texture)) => texture,
                    _ => self.black(size)?,
                };
                self.copy_into(&bordered, &frame);
                Pixels::Bordered(bordered)
            }
        };
        self.content = Some(Content {
            pixels,
            captured,
            size,
        });
        Ok(())
    }

    fn black(&self, size: (u32, u32)) -> Result<ID3D11Texture2D> {
        let black = vec![0u32; (size.0 * size.1) as usize];
        let black = D3D11_SUBRESOURCE_DATA {
            pSysMem: black.as_ptr().cast(),
            SysMemPitch: size.0 * 4,
            SysMemSlicePitch: 0,
        };
        (self.gpu).texture(DXGI_FORMAT_B8G8R8A8_UNORM, size, Some(&black))
    }

    /// (What's encoded has an even number of rows and columns.)
    fn copy_into(&self, texture: &ID3D11Texture2D, frame: &Frame) {
        let region = D3D11_BOX {
            right: frame.size.0 & !1,
            bottom: frame.size.1 & !1,
            back: 1,
            ..Default::default()
        };
        let (context, from) = (&self.gpu.context, &frame.texture);
        unsafe { context.CopySubresourceRegion(texture, 0, 0, 0, 0, from, 0, Some(&region)) };
    }

    fn content(&self) -> Result<&Content> {
        self.content.as_ref().context(NOTHING)
    }

    /// Makes a copy of this size.
    pub fn copy(&self, size: (u32, u32)) -> Result<Scaled> {
        Scaled::new(&self.gpu, self.content()?.size, size)
    }

    /// Brings a copy up to date.
    pub fn refresh(&mut self, copy: &Scaled) -> Result<()> {
        if self.scaler.is_none() {
            self.scaler = Some(Scaler::new(&self.gpu)?);
        }
        let picture = readable(&self.gpu, self.content()?.texture())?;
        let scaler = self.scaler.as_ref().context(NOTHING)?;
        scaler.scale(&picture, copy);
        // Windows waits for what the GPU was told to read before it draws the next picture there,
        // but the GPU isn't told by itself until something needs the copy, maybe too late.
        unsafe { self.gpu.context.Flush() };
        Ok(())
    }

    /// What Windows captured: while someone has it, the picture stays as it is, whatever comes
    /// next. `None` if the next one goes to the same place.
    pub fn frame(&self) -> Option<Arc<Frame>> {
        match &self.content.as_ref()?.pixels {
            Pixels::Captured(frame) => Some(frame.clone()),
            Pixels::Bordered(_) => None,
        }
    }

    /// Where the picture is, or a copy of it. That's another texture for each picture.
    pub fn texture(&self, copy: Option<&Scaled>) -> Result<ID3D11Texture2D> {
        match copy {
            Some(copy) => Ok(copy.texture().clone()),
            None => Ok(self.content()?.texture().clone()),
        }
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
