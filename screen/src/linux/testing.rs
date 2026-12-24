//! For tests: the same as `../testing.rs` has for Windows.

use super::{
    decoder::Planes,
    egl::{Context, For, gl},
    gpu::{Gpu, Texture, Upload},
};
use std::sync::Arc;

/// What a picture to share is drawn to.
pub fn upload(gpu: &Gpu, size: (u32, u32)) -> Upload {
    let context = Upload::context(&gpu.display).unwrap();
    Upload::new(&context, gl::BGRA, size).unwrap()
}

/// Something to share, with nothing in it.
pub fn texture(gpu: &Gpu, size: (u32, u32)) -> Texture {
    Texture::new(upload(gpu, size).image().unwrap(), size)
}

/// The luma of a decoded picture.
pub fn luma(gpu: &Gpu, planes: &Arc<Planes>, size: (u32, u32)) -> Vec<u8> {
    let context = Context::new(&gpu.display, For::Textures).unwrap();
    let gl = context.enter(None).unwrap();
    let texture = gl.texture_of(&planes.images[0], gl::NEAREST).unwrap();
    let target = gl.target(texture).unwrap();
    gl.read(target, size, gl::RED).unwrap()
}

/// Waits until the GPU has done all it was told. (It has.)
pub fn finish(_: &Gpu) {}
