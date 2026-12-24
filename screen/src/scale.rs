//! Smaller copies of a picture, for viewers who want or get less than what's captured.

use crate::{
    gpu::Gpu,
    shader::{Program, Source, whole},
};
use anyhow::{Context as _, Result};
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};

static RESIZE: Source = Source::new(include_str!("scale.hlsl"), [c"cover", c"resize"]);

/// A smaller copy of a picture.
pub struct Scaled {
    /// Only narrower so far: the first of two steps. (Not clipped to what can be shown.)
    narrower: Target,
    copy: Target,
    /// The size of the picture, and of the copy.
    from: (u32, u32),
    pub size: (u32, u32),
}

// SAFETY: any thread may use textures and views of them.
unsafe impl Send for Scaled {}

impl Scaled {
    /// Of a picture of size `from`.
    pub fn new(gpu: &Gpu, from: (u32, u32), size: (u32, u32)) -> Result<Self> {
        Ok(Self {
            narrower: Target::new(gpu, DXGI_FORMAT_R16G16B16A16_FLOAT, (size.0, from.1))?,
            copy: Target::new(gpu, DXGI_FORMAT_B8G8R8A8_UNORM, size)?,
            from,
            size,
        })
    }

    pub const fn texture(&self) -> &ID3D11Texture2D {
        &self.copy.texture
    }
}

/// A texture that's drawn to, and read.
struct Target {
    texture: ID3D11Texture2D,
    drawn: ID3D11RenderTargetView,
    read: ID3D11ShaderResourceView,
}

impl Target {
    fn new(gpu: &Gpu, format: DXGI_FORMAT, size: (u32, u32)) -> Result<Self> {
        let texture = gpu.texture(format, size, None)?;
        let mut drawn = None;
        unsafe { (gpu.device).CreateRenderTargetView(&texture, None, Some(&mut drawn))? };
        Ok(Self {
            drawn: drawn.context("CreateRenderTargetView returned nothing")?,
            read: readable(gpu, &texture)?,
            texture,
        })
    }
}

/// For shaders to read the texture by.
pub fn readable(gpu: &Gpu, texture: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
    let mut view = None;
    unsafe { (gpu.device).CreateShaderResourceView(texture, None, Some(&mut view))? };
    view.context("CreateShaderResourceView returned nothing")
}

/// What the shader is told, as it declares it.
#[repr(C)]
struct Step {
    axis: i32,
    scale: f32,
    taps: i32,
    last: i32,
}

/// Scales pictures down, and keeps them sharp.
pub struct Scaler {
    gpu: Gpu,
    program: Program,
}

impl Scaler {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        Ok(Self {
            gpu: gpu.clone(),
            program: Program::new::<Step>(&gpu.device, &RESIZE)?,
        })
    }

    /// Makes `copy` a copy of `picture`.
    pub fn scale(&self, picture: &ID3D11ShaderResourceView, copy: &Scaled) {
        let (from, to) = (copy.from, copy.size);
        self.draw(0, (picture, from.0), (&copy.narrower, (to.0, from.1)));
        self.draw(1, (&copy.narrower.read, from.1), (&copy.copy, to));
    }

    /// Scales a picture, which has this length along an axis, to a target of this size.
    fn draw(
        &self,
        axis: usize,
        (picture, length): (&ID3D11ShaderResourceView, u32),
        (target, size): (&Target, (u32, u32)),
    ) {
        let to = [size.0, size.1][axis];
        let step = Step {
            axis: axis as i32,
            scale: length as f32 / to as f32,
            taps: taps(length, to),
            last: length as i32 - 1,
        };
        let context = &self.gpu.context;
        let picture = [Some(picture.clone())];
        (self.program).draw(context, &target.drawn, whole(size), &picture, &step);
    }
}

/// How many texels each pixel is made of, for `from` of them along an axis scaled to `to`
/// pixels: the filter reaches two pixels either way.
fn taps(from: u32, to: u32) -> i32 {
    2 * (2 * from).div_ceil(to) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, Scene};

    #[test]
    fn copies_look_the_same() {
        for gpu in testing::gpus() {
            let (from, to) = ((1280, 720), (640, 360));
            let mut scene = Scene::new(&gpu, from);
            scene.draw(3);
            let copy = Scaled::new(&gpu, from, to).unwrap();
            let picture = readable(&gpu, &scene.texture).unwrap();
            Scaler::new(&gpu).unwrap().scale(&picture, &copy);
            // As large as four pixels together, about.
            let (large, large_row) = gpu.read(&scene.texture).unwrap();
            let (small, small_row) = gpu.read(copy.texture()).unwrap();
            let mean = |x: usize, y: usize, channel: usize| {
                let at = |x: usize, y: usize| i32::from(large[y * large_row + x * 4 + channel]);
                (at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1)) / 4
            };
            // Where colors change slowly.
            for (x, y) in (10..350).step_by(17).map(|i| (330 + i % 300, i)) {
                for channel in 0..3 {
                    let is = i32::from(small[y * small_row + x * 4 + channel]);
                    let should = mean(x * 2, y * 2, channel);
                    let name = &gpu.name;
                    assert!((is - should).abs() < 6, "{name}: {is}, not {should}");
                }
            }
        }
    }

    #[test]
    fn enough_texels_are_taken_in() {
        assert_eq!(taps(1440, 1440), 4);
        assert_eq!(taps(1440, 1080), 6);
        assert_eq!(taps(2160, 1080), 8);
    }
}
