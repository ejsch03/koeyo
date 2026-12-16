//! Small programs for the GPU.

use anyhow::{Context as _, Result, anyhow, bail};
use std::{ffi::c_void, ptr::null, slice};
use windows::{
    Win32::{
        Graphics::{Direct3D::ID3DBlob, Direct3D11::*},
        System::LibraryLoader::{GetProcAddress, LoadLibraryW},
    },
    core::{HRESULT, PCSTR, s, w},
};

/// What draws something: a triangle that covers everything, and what's in it.
pub struct Program {
    vertices: ID3D11VertexShader,
    pixels: ID3D11PixelShader,
    /// What it's told.
    settings: ID3D11Buffer,
}

impl Program {
    /// Of a source text, with the names of its two functions, and told a `T`.
    pub fn new<T>(
        device: &ID3D11Device,
        source: &str,
        [vertices, pixels]: [PCSTR; 2],
    ) -> Result<Self> {
        let vertex_code = compile(source, vertices, s!("vs_5_0"))?;
        let pixel_code = compile(source, pixels, s!("ps_5_0"))?;
        let (mut vertices, mut pixels, mut settings) = (None, None, None);
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<T>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        unsafe {
            device.CreateVertexShader(bytes(&vertex_code), None, Some(&mut vertices))?;
            device.CreatePixelShader(bytes(&pixel_code), None, Some(&mut pixels))?;
            device.CreateBuffer(&desc, None, Some(&mut settings))?;
        }
        Ok(Self {
            vertices: vertices.context("CreateVertexShader returned nothing")?,
            pixels: pixels.context("CreatePixelShader returned nothing")?,
            settings: settings.context("CreateBuffer returned nothing")?,
        })
    }

    /// Draws to `target`, within `viewport`, from `textures`. `settings` is what it was made
    /// for.
    pub fn draw<T>(
        &self,
        context: &ID3D11DeviceContext,
        target: &ID3D11RenderTargetView,
        viewport: D3D11_VIEWPORT,
        textures: &[Option<ID3D11ShaderResourceView>],
        settings: &T,
    ) {
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
        unsafe {
            context.UpdateSubresource(&self.settings, 0, None, (&raw const *settings).cast(), 0, 0);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertices, None);
            context.PSSetShader(&self.pixels, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.settings.clone())]));
            // First what's drawn to, which may not be read at the same time.
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.PSSetShaderResources(0, Some(textures));
            context.RSSetViewports(Some(&[viewport]));
            context.Draw(3, 0);
            // The textures are for others to use again.
            context.PSSetShaderResources(0, Some(&vec![None; textures.len()]));
            context.OMSetRenderTargets(None, None);
        }
    }
}

/// All of a picture of this size.
pub fn whole((width, height): (u32, u32)) -> D3D11_VIEWPORT {
    D3D11_VIEWPORT {
        Width: width as f32,
        Height: height as f32,
        MaxDepth: 1.0,
        ..Default::default()
    }
}

/// What a blob holds.
fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: it's valid as long as the blob is.
    unsafe { slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}

/// `D3DCompile`, see d3dcompiler.h.
type Compile = unsafe extern "system" fn(
    source: *const c_void,
    size: usize,
    name: PCSTR,
    defines: *const c_void,
    include: *const c_void,
    entry: PCSTR,
    target: PCSTR,
    flags: u32,
    effect_flags: u32,
    code: *mut Option<ID3DBlob>,
    errors: *mut Option<ID3DBlob>,
) -> HRESULT;

/// Compiles a shader, with the compiler that comes with Windows.
fn compile(source: &str, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let (mut code, mut errors) = (None, None);
    // SAFETY: the library is never unloaded, and the type is the function's.
    let status = unsafe {
        let library = LoadLibraryW(w!("d3dcompiler_47.dll"))
            .map_err(|e| anyhow!("d3dcompiler_47.dll not found ({e})"))?;
        let compile = GetProcAddress(library, s!("D3DCompile"))
            .context("d3dcompiler_47.dll lacks D3DCompile")?;
        let compile: Compile = std::mem::transmute(compile);
        compile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            null(),
            null(),
            entry,
            target,
            0,
            0,
            &mut code,
            &mut errors,
        )
    };
    match (status.is_ok(), code) {
        (true, Some(code)) => Ok(code),
        _ => {
            let errors = errors.map(|errors| String::from_utf8_lossy(bytes(&errors)).into_owned());
            bail!(
                "compiling a shader failed: {}",
                errors.unwrap_or_else(|| status.message())
            )
        }
    }
}
