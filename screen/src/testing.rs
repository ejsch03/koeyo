//! For tests: pictures to share, and what to compare them by.

use crate::gpu::{Gpu, Texture};
use std::thread;
#[cfg(windows)]
use {
    std::time::Duration,
    windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*},
};

#[cfg(target_os = "linux")]
pub use crate::linux::testing::{finish, luma, texture};

/// All that can do video. Machines that build this may have none.
pub fn gpus() -> Vec<Gpu> {
    let gpus = Gpu::all().unwrap();
    let decodes = |gpu: &Gpu| crate::decoder::Decoder::new(gpu).is_ok();
    gpus.into_iter().filter(decodes).collect()
}

/// Something like a page of text that scrolls, beside something that moves in colors.
pub struct Scene {
    #[cfg(windows)]
    gpu: Gpu,
    #[cfg(target_os = "linux")]
    upload: crate::gpu::Upload,
    pub texture: Texture,
    size: (u32, u32),
    pixels: Vec<[u8; 4]>,
    /// Other noise in each picture, which takes as many bits as there are.
    pub grain: bool,
}

impl Scene {
    pub fn new(gpu: &Gpu, size: (u32, u32)) -> Self {
        #[cfg(target_os = "linux")]
        let upload = crate::linux::testing::upload(gpu, size);
        Self {
            #[cfg(windows)]
            texture: texture(gpu, size),
            #[cfg(windows)]
            gpu: gpu.clone(),
            #[cfg(target_os = "linux")]
            texture: Texture::new(upload.image().unwrap(), size),
            #[cfg(target_os = "linux")]
            upload,
            size,
            pixels: vec![[0; 4]; (size.0 * size.1) as usize],
            grain: false,
        }
    }

    pub fn draw(&mut self, time: u32) {
        let (width, height) = self.size;
        let grain = self.grain;
        // On all cores: it's a lot for one, without optimization.
        let cores = thread::available_parallelism().map_or(1, usize::from);
        let rows = (height as usize).div_ceil(cores);
        thread::scope(|scope| {
            let parts = self.pixels.chunks_mut(rows * width as usize);
            for (first, part) in (0..).step_by(rows).zip(parts) {
                scope.spawn(move || {
                    for (y, row) in (first..).zip(part.chunks_exact_mut(width as usize)) {
                        draw_row(row, y, time);
                        if grain {
                            add_grain(row, y, time);
                        }
                    }
                });
            }
        });
        #[cfg(windows)]
        unsafe {
            let pixels = self.pixels.as_ptr().cast();
            let context = &self.gpu.context;
            context.UpdateSubresource(&self.texture, 0, None, pixels, width * 4, 0);
        }
        #[cfg(target_os = "linux")]
        (self.upload)
            .fill(self.pixels.as_flattened(), width as usize * 4)
            .unwrap();
    }

    /// How bright each pixel is, as BT.601 has it, from 16 to 235.
    pub fn luma(&self) -> Vec<u8> {
        let luma = |&[b, g, r, _]: &[u8; 4]| {
            let [b, g, r] = [b, g, r].map(f32::from);
            (16.0 + (0.299 * r + 0.587 * g + 0.114 * b) * 219.0 / 255.0).round() as u8
        };
        self.pixels.iter().map(luma).collect()
    }
}

fn draw_row(row: &mut [[u8; 4]], y: u32, time: u32) {
    let width = row.len() as u32;
    let half = width / 2;
    let line = y + time * 2;
    for x in 0..half {
        // Letters of 6x10 pixels in lines of 16.
        let (column, line_at) = (x / 8, line / 16);
        let letter = column
            .wrapping_mul(2_654_435_761)
            .wrapping_add(line_at.wrapping_mul(0x9e37_79b1))
            >> 3;
        let dot = (x % 8) / 2 + (line % 16) / 2 * 3;
        let ink = x % 8 < 6 && line % 16 < 10 && letter >> (dot % 16) & 1 == 1;
        row[x as usize] = if ink { [30, 30, 30, 255] } else { [245; 4] };
    }
    for x in half..width {
        let wave = |a: u32, b: u32, c: u32| {
            let t = (x * a + y * b + time * c) as f32 / 160.0;
            (t.sin() * 100.0 + 128.0) as u8
        };
        row[x as usize] = [wave(1, 2, 3), wave(2, 1, 2), wave(1, 1, 5), 255];
    }
}

fn add_grain(row: &mut [[u8; 4]], y: u32, time: u32) {
    let mut random = (y * 7919 + time).wrapping_mul(2_654_435_761) | 1;
    for pixel in row {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        let noise = (random >> 26) as u8;
        *pixel = pixel.map(|color| color / 4 * 3 + noise);
    }
}

/// Something to share, with nothing in it.
#[cfg(windows)]
pub fn texture(gpu: &Gpu, size: (u32, u32)) -> Texture {
    gpu.texture(DXGI_FORMAT_B8G8R8A8_UNORM, size, None).unwrap()
}

/// The luma of a decoded picture.
#[cfg(windows)]
pub fn luma(gpu: &Gpu, texture: &ID3D11Texture2D, size: (u32, u32)) -> Vec<u8> {
    let (bytes, pitch) = gpu.read(texture).unwrap();
    let rows = bytes.chunks(pitch).take(size.1 as usize);
    rows.flat_map(|row| &row[..size.0 as usize])
        .copied()
        .collect()
}

/// How alike two pictures are, in decibels: 30 is bad, 40 is good.
pub fn psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let square = |(a, b): (&u8, &u8)| (f64::from(*a) - f64::from(*b)).powi(2);
    let error = a.iter().zip(b).map(square).sum::<f64>() / a.len() as f64;
    10.0 * (255.0 * 255.0 / error.max(1e-9)).log10()
}

/// Waits until the GPU has done all it was told.
#[cfg(windows)]
pub fn finish(gpu: &Gpu) {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    unsafe {
        gpu.device.CreateQuery(&desc, Some(&mut query)).unwrap();
        let query = query.unwrap();
        gpu.context.End(&query);
        let mut done = 0i32;
        let size = size_of_val(&done) as u32;
        while done == 0 {
            let to = Some((&raw mut done).cast());
            let _ = gpu.context.GetData(&query, to, size, 0);
            thread::sleep(Duration::from_micros(50));
        }
    }
}
