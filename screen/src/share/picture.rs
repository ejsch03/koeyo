//! The newest picture of what's captured, as a texture on the GPU.

use crate::{
    capture::Frame,
    encoder::{Source, picture_size},
    gpu::Gpu,
    scale::{Scaled, Scaler, readable},
};
use anyhow::{Context as _, Result};
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM};

/// There's nothing to encode.
const NOTHING: &str = "nothing was captured yet";

/// What each captured picture is copied into, for encoders to read whenever they like.
pub struct Picture {
    gpu: Gpu,
    content: Option<Content>,
    /// Makes copies of it, once there's a need for them.
    scaler: Option<Scaler>,
}

struct Content {
    texture: ID3D11Texture2D,
    read: ID3D11ShaderResourceView,
    /// The size of what's captured, which the texture's may exceed (see [`picture_size`]).
    captured: (u32, u32),
    size: (u32, u32),
}

impl Content {
    /// For captured pictures of this size.
    fn new(gpu: &Gpu, captured: (u32, u32)) -> Result<Self> {
        let size = picture_size(captured.0, captured.1);
        // What's beyond the captured picture is black.
        let black = vec![0u32; (size.0 * size.1) as usize];
        let black = D3D11_SUBRESOURCE_DATA {
            pSysMem: black.as_ptr().cast(),
            SysMemPitch: size.0 * 4,
            SysMemSlicePitch: 0,
        };
        let texture = gpu.texture(DXGI_FORMAT_B8G8R8A8_UNORM, size, Some(&black))?;
        Ok(Self {
            read: readable(gpu, &texture)?,
            texture,
            captured,
            size,
        })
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

    /// Its size, once there's one.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.content.as_ref().map(|content| content.size)
    }

    /// Whether pictures of this size go into the texture there is.
    pub fn fits(&self, captured: (u32, u32)) -> bool {
        (self.content.as_ref()).is_some_and(|content| content.captured == captured)
    }

    /// Takes a new one. If it doesn't fit, no encoder may be left that reads the old texture.
    pub fn take(&mut self, frame: &Frame) -> Result<()> {
        if !self.fits(frame.size) {
            self.content = None;
        }
        let content = match &mut self.content {
            Some(content) => content,
            none => none.insert(Content::new(&self.gpu, frame.size)?),
        };
        let region = D3D11_BOX {
            right: frame.size.0 & !1,
            bottom: frame.size.1 & !1,
            back: 1,
            ..Default::default()
        };
        let (to, from) = (&content.texture, &frame.texture);
        let context = &self.gpu.context;
        unsafe { context.CopySubresourceRegion(to, 0, 0, 0, 0, from, 0, Some(&region)) };
        Ok(())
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
        let (scaler, content) = (self.scaler.as_ref(), self.content()?);
        scaler.context(NOTHING)?.scale(&content.read, copy);
        Ok(())
    }

    /// The picture, or a copy of it, as it is whenever an encoder reads it.
    pub fn source(&self, copy: Option<&Scaled>) -> Result<Source> {
        let content = self.content()?;
        let (texture, size) = match copy {
            Some(copy) => (copy.texture(), copy.size),
            None => (&content.texture, content.size),
        };
        Ok(Source {
            gpu: self.gpu.clone(),
            texture: texture.clone(),
            size,
        })
    }
}
