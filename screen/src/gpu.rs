//! A GPU, to use with Direct3D 11.

use crate::kinds::sources::Thumbnail;
use anyhow::{Context as _, Result};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::HMONITOR,
        },
    },
    core::Interface,
};

/// Who makes GPUs, as they call themselves.
const NVIDIA: u32 = 0x10de;

/// A GPU. Any thread may use it, though one at a time.
#[derive(Clone, Debug)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub is_nvidia: bool,
    /// What it's called.
    pub name: String,
}

impl Gpu {
    /// The one that Windows prefers.
    pub fn new() -> Result<Self> {
        Self::on(None)
    }

    /// The one that a monitor is connected to.
    pub fn of_monitor(monitor: HMONITOR) -> Result<Self> {
        for gpu in adapters()? {
            let mut outputs = 0..;
            while let Some(Ok(output)) = outputs.next().map(|i| unsafe { gpu.EnumOutputs(i) }) {
                if unsafe { output.GetDesc()? }.Monitor == monitor {
                    return Self::on(Some(&gpu));
                }
            }
        }
        Self::new()
    }

    /// All there are.
    pub fn all() -> Result<Vec<Self>> {
        let gpus = adapters()?.into_iter();
        // (One draws on the CPU, and can't do video.)
        let real = |gpu: &IDXGIAdapter1| {
            let desc = unsafe { gpu.GetDesc1() };
            desc.is_ok_and(|desc| desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
        };
        Ok(gpus
            .filter(real)
            .filter_map(|gpu| Self::on(Some(&gpu)).ok())
            .collect())
    }

    fn on(adapter: Option<&IDXGIAdapter1>) -> Result<Self> {
        let adapter = adapter.map(|adapter| adapter.cast::<IDXGIAdapter>());
        let adapter = adapter.transpose()?;
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                adapter.as_ref(),
                match adapter {
                    Some(_) => D3D_DRIVER_TYPE_UNKNOWN,
                    None => D3D_DRIVER_TYPE_HARDWARE,
                },
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("opening the GPU")?;
        }
        let device = device.context("there's no GPU")?;
        let context = context.context("the GPU has no context")?;
        // Encoders and decoders use the context too, from threads of their own.
        let shared: ID3D11Multithread = context.cast()?;
        let _ = unsafe { shared.SetMultithreadProtected(true) };
        let desc = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? };
        let name = String::from_utf16_lossy(&desc.Description);
        Ok(Self {
            device,
            context,
            is_nvidia: desc.VendorId == NVIDIA,
            name: name.trim_end_matches('\0').into(),
        })
    }

    /// A texture, to draw into and to read.
    pub fn texture(
        &self,
        format: DXGI_FORMAT,
        size: (u32, u32),
        content: Option<&D3D11_SUBRESOURCE_DATA>,
    ) -> Result<ID3D11Texture2D> {
        let bind = D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0;
        self.texture_for(&texture_desc(format, size, bind as u32), content)
    }

    pub fn texture_for(
        &self,
        desc: &D3D11_TEXTURE2D_DESC,
        content: Option<&D3D11_SUBRESOURCE_DATA>,
    ) -> Result<ID3D11Texture2D> {
        let content = content.map(|content| &raw const *content);
        let mut texture = None;
        unsafe { (self.device).CreateTexture2D(desc, content, Some(&mut texture))? };
        texture.context("CreateTexture2D returned no texture")
    }

    /// A small picture that was drawn to a texture, whose pixels are blue, green, red and alpha.
    pub fn thumbnail(&self, texture: &ID3D11Texture2D, size: (u32, u32)) -> Result<Thumbnail> {
        let (bytes, row) = self.read(texture)?;
        let rows = bytes.chunks(row).take(size.1 as usize);
        let pixels = rows.flat_map(|row| row[..size.0 as usize * 4].as_chunks::<4>().0);
        Ok(Thumbnail {
            pixels: pixels.flat_map(|&[b, g, r, _]| [r, g, b, 255]).collect(),
            size,
        })
    }

    /// What's in a texture: rows of bytes, and how many each has. Slow, so it's for tests and
    /// small pictures.
    pub fn read(&self, texture: &ID3D11Texture2D) -> Result<(Vec<u8>, usize)> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let copy = self.texture_for(&desc, None)?;
        let rows = match desc.Format {
            DXGI_FORMAT_NV12 => desc.Height * 3 / 2,
            _ => desc.Height,
        } as usize;
        unsafe {
            self.context.CopyResource(&copy, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            // SAFETY: that's how much is mapped, until it's unmapped.
            let bytes = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * rows);
            let bytes = bytes.to_vec();
            self.context.Unmap(&copy, 0);
            Ok((bytes, pitch))
        }
    }
}

// SAFETY: devices can be used from any thread, and so can contexts that are protected.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

fn adapters() -> Result<Vec<IDXGIAdapter1>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    Ok((0..)
        .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok())
        .collect())
}

/// A plain texture, used for what `bind` says.
pub fn texture_desc(
    format: DXGI_FORMAT,
    (width, height): (u32, u32),
    bind: u32,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    }
}
