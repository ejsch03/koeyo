//! The video encoders and decoders in GPUs, as Linux' drivers offer them (VA-API): Mesa's for
//! AMD's, and Intel's own.

mod sys;

use super::egl::{Plane, Shared, UNKNOWN_LAYOUT, fourcc};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use libloading::Library;
use std::{
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    fs::File,
    mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    ptr, slice,
    sync::{Arc, OnceLock},
};

pub use sys::*;

/// What was loaded.
struct Loaded {
    va: Va,
    display_of: unsafe extern "C" fn(c_int) -> VADisplay,
}

fn load() -> Result<Loaded> {
    // SAFETY: loading it does nothing but set it up. (It has the rest of VA-API with it.)
    let library = unsafe { Library::new("libva-drm.so.2") }.context("there's no VA-API")?;
    // SAFETY: that's how `va_drm.h` declares it. The library stays, as it goes with the rest.
    let display_of = *unsafe { library.get(b"vaGetDisplayDRM\0")? };
    let va = unsafe { Va::from_library(library) }.context("VA-API is too old")?;
    Ok(Loaded { va, display_of })
}

fn loaded() -> Result<&'static Loaded> {
    static LOADED: OnceLock<Result<Loaded, String>> = OnceLock::new();
    let loaded = LOADED.get_or_init(|| load().map_err(|e| format!("{e:#}")));
    loaded.as_ref().map_err(|e| anyhow!("{e}"))
}

unsafe extern "C" fn log_error(_: *mut c_void, message: *const c_char) {
    let message = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    tracing::warn!("VA-API: {}", message.trim_end());
}

unsafe extern "C" fn log_info(_: *mut c_void, message: *const c_char) {
    let message = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    tracing::debug!("VA-API: {}", message.trim_end());
}

/// A GPU's driver for video. Any thread may use it.
pub struct Display {
    va: &'static Va,
    raw: VADisplay,
    /// What the driver calls itself.
    pub driver: String,
    /// The GPU's, which has to stay open.
    _node: File,
}

// SAFETY: the library may be called from any thread.
unsafe impl Send for Display {}
unsafe impl Sync for Display {}

/// What encodes or decodes, among all that a GPU can do.
#[derive(Clone, Copy)]
pub struct Way {
    pub profile: VAProfile,
    pub entrypoint: VAEntrypoint,
}

/// Decodes HEVC with 8 bits.
pub const DECODE: Way = Way {
    profile: VAProfileHEVCMain,
    entrypoint: VAEntrypointVLD,
};

/// Encodes it.
pub const ENCODE: Way = Way {
    profile: VAProfileHEVCMain,
    entrypoint: VAEntrypointEncSlice,
};

/// The same with another part of the GPU, which is all that some of Intel's have for it.
pub const ENCODE_LOW_POWER: Way = Way {
    profile: VAProfileHEVCMain,
    entrypoint: VAEntrypointEncSliceLP,
};

impl Display {
    /// Opens the GPU with that file.
    pub fn open(node: &Path) -> Result<Arc<Self>> {
        let Loaded { va, display_of } = loaded()?;
        let file = File::options().read(true).write(true).open(node);
        let file = file.with_context(|| format!("can't open {}", node.display()))?;
        let (mut major, mut minor) = (0, 0);
        unsafe {
            let raw = display_of(file.as_raw_fd());
            ensure!(!raw.is_null(), "VA-API doesn't take the GPU");
            va.vaSetErrorCallback(raw, Some(log_error), ptr::null_mut());
            va.vaSetInfoCallback(raw, Some(log_info), ptr::null_mut());
            let ready = va.vaInitialize(raw, &mut major, &mut minor);
            if let Err(e) = check(va, ready) {
                va.vaTerminate(raw);
                return Err(e.context("the GPU has no driver for video"));
            }
            let vendor = va.vaQueryVendorString(raw);
            let driver = match vendor.is_null() {
                true => String::new(),
                false => CStr::from_ptr(vendor).to_string_lossy().into(),
            };
            tracing::debug!(major, minor, driver, "VA-API is ready");
            Ok(Arc::new(Self {
                va,
                raw,
                driver,
                _node: file,
            }))
        }
    }

    fn check(&self, status: VAStatus) -> Result<()> {
        check(self.va, status)
    }

    /// Whether the GPU can do this.
    pub fn can(&self, way: Way) -> bool {
        let mut count = unsafe { self.va.vaMaxNumEntrypoints(self.raw) }.max(0);
        let mut found = vec![0; count as usize];
        let status = unsafe {
            let to = found.as_mut_ptr();
            (self.va).vaQueryConfigEntrypoints(self.raw, way.profile, to, &mut count)
        };
        let found = found.iter().take(count.max(0) as usize);
        self.check(status).is_ok() && found.copied().any(|found| found == way.entrypoint)
    }

    /// What it offers of something, if it says.
    pub fn offers(&self, way: Way, kind: VAConfigAttribType) -> Option<u32> {
        let mut attribute = VAConfigAttrib {
            type_: kind,
            value: 0,
        };
        let status = unsafe {
            let to = &mut attribute;
            (self.va).vaGetConfigAttributes(self.raw, way.profile, way.entrypoint, to, 1)
        };
        let known = attribute.value != VA_ATTRIB_NOT_SUPPORTED;
        (self.check(status).is_ok() && known).then_some(attribute.value)
    }

    /// `NV12` images for video, whose size is rounded up as it takes. `usage` is what for.
    pub fn surfaces(
        self: &Arc<Self>,
        size: (u32, u32),
        count: usize,
        usage: u32,
    ) -> Result<Vec<Surface>> {
        let integer = |value: u32| VAGenericValue {
            type_: VAGenericValueTypeInteger,
            value: _VAGenericValue__bindgen_ty_1 { i: value as i32 },
        };
        let attribute = |kind, value| VASurfaceAttrib {
            type_: kind,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: integer(value),
        };
        let mut attributes = [
            attribute(VASurfaceAttribPixelFormat, VA_FOURCC_NV12),
            attribute(VASurfaceAttribUsageHint, usage),
        ];
        let mut ids = vec![0; count];
        // (Not all drivers know of hints.)
        for known in [2, 1] {
            let status = unsafe {
                self.va.vaCreateSurfaces(
                    self.raw,
                    VA_RT_FORMAT_YUV420,
                    size.0,
                    size.1,
                    ids.as_mut_ptr(),
                    count as c_uint,
                    attributes.as_mut_ptr(),
                    known,
                )
            };
            match self.check(status) {
                Ok(()) => break,
                Err(e) if known == 1 => return Err(e.context("there's no room for pictures")),
                Err(_) => {}
            }
        }
        let surface = |id| Surface {
            display: self.clone(),
            id,
            size,
        };
        Ok(ids.into_iter().map(surface).collect())
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        unsafe { self.va.vaTerminate(self.raw) };
    }
}

fn check(va: &Va, status: VAStatus) -> Result<()> {
    if status == VA_STATUS_SUCCESS as VAStatus {
        return Ok(());
    }
    let what = unsafe { CStr::from_ptr(va.vaErrorStr(status)) };
    bail!("{} (VA-API error {status:#x})", what.to_string_lossy())
}

/// An image for video.
pub struct Surface {
    display: Arc<Display>,
    pub id: VASurfaceID,
    pub size: (u32, u32),
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { (self.display.va).vaDestroySurfaces(self.display.raw, &mut self.id, 1) };
    }
}

impl Surface {
    /// Waits until the GPU is done with it.
    pub fn wait(&self) -> Result<()> {
        let status = unsafe { (self.display.va).vaSyncSurface(self.display.raw, self.id) };
        self.display.check(status)
    }

    /// Shares it with others: its brightness, and its colors, which are half as large.
    ///
    /// Intel's driver also makes it readable for them then, each time.
    pub fn share(&self, write: bool) -> Result<[Shared; 2]> {
        let mut found = VADRMPRIMESurfaceDescriptor::default();
        let access = match write {
            true => VA_EXPORT_SURFACE_READ_WRITE,
            false => VA_EXPORT_SURFACE_READ_ONLY,
        };
        let status = unsafe {
            (self.display.va).vaExportSurfaceHandle(
                self.display.raw,
                self.id,
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                access | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
                (&raw mut found).cast(),
            )
        };
        self.display
            .check(status)
            .context("the GPU keeps the picture to itself")?;
        let count = (found.num_objects as usize).min(found.objects.len());
        // SAFETY: they're ours now.
        let files = found.objects[..count]
            .iter()
            .map(|object| unsafe { OwnedFd::from_raw_fd(object.fd) })
            .collect::<Vec<_>>();
        ensure!(found.num_layers == 2, "it isn't NV12");
        let layer = |i: usize, size| {
            let layer = &found.layers[i];
            let planes = (0..(layer.num_planes as usize).min(4)).map(|plane| {
                let object = layer.object_index[plane] as usize;
                let file = files.get(object).context("part of it is missing")?;
                Ok(Plane {
                    fd: file.try_clone()?,
                    offset: layer.offset[plane],
                    pitch: layer.pitch[plane],
                })
            });
            let object = layer.object_index[0] as usize;
            anyhow::Ok(Shared {
                size,
                format: layer.drm_format,
                modifier: found.objects[..count]
                    .get(object)
                    .map_or(UNKNOWN_LAYOUT, |object| object.drm_format_modifier),
                planes: planes.collect::<Result<_>>()?,
            })
        };
        // (It may be larger than it was asked for.)
        let (width, height) = (found.width, found.height);
        Ok([
            layer(0, (width, height))?,
            layer(1, (width.div_ceil(2), height.div_ceil(2)))?,
        ])
    }

    /// Copies it to ordinary memory: `NV12`, with so many bytes for each row of `size.0` pixels.
    pub fn read(&self, size: (u32, u32)) -> Result<Vec<u8>> {
        let (va, display) = (self.display.va, self.display.raw);
        let mut format = VAImageFormat {
            fourcc: VA_FOURCC_NV12,
            byte_order: 1, // the lowest first
            bits_per_pixel: 12,
            ..Default::default()
        };
        let mut image = VAImage::default();
        let (width, height) = (self.size.0.min(size.0), self.size.1.min(size.1));
        let status = unsafe {
            va.vaCreateImage(
                display,
                &mut format,
                size.0 as c_int,
                size.1 as c_int,
                &mut image,
            )
        };
        self.display.check(status).context("can't read pictures")?;
        let _guard = Guard(|| unsafe {
            va.vaDestroyImage(display, image.image_id);
        });
        let status =
            unsafe { va.vaGetImage(display, self.id, 0, 0, width, height, image.image_id) };
        self.display
            .check(status)
            .context("can't read the picture")?;
        let mapped = Mapped::new(&self.display, image.buf)?;
        let mut pixels = Vec::with_capacity((size.0 * size.1 * 3 / 2) as usize);
        for (plane, rows) in [(0, size.1), (1, size.1 / 2)] {
            let (offset, pitch) = (image.offsets[plane], image.pitches[plane]);
            for row in 0..rows as usize {
                let at = offset as usize + row * pitch as usize;
                let end = at + size.0 as usize;
                ensure!(end <= image.data_size as usize, "the picture is too small");
                // SAFETY: that much is mapped.
                pixels.extend_from_slice(unsafe {
                    slice::from_raw_parts(mapped.at.cast::<u8>().add(at), size.0 as usize)
                });
            }
        }
        Ok(pixels)
    }
}

/// Does something at the end.
struct Guard<F: FnMut()>(F);

impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        self.0();
    }
}

/// A buffer whose content can be read.
struct Mapped<'a> {
    display: &'a Display,
    id: VABufferID,
    at: *mut c_void,
}

impl<'a> Mapped<'a> {
    fn new(display: &'a Display, id: VABufferID) -> Result<Self> {
        let mut at = ptr::null_mut();
        let status = unsafe { (display.va).vaMapBuffer(display.raw, id, &mut at) };
        display.check(status)?;
        ensure!(!at.is_null(), "there's nothing to read");
        Ok(Self { display, id, at })
    }
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        unsafe { (self.display.va).vaUnmapBuffer(self.display.raw, self.id) };
    }
}

/// A part of the GPU that's set up to encode or decode pictures of one size.
pub struct Session {
    pub display: Arc<Display>,
    config: VAConfigID,
    context: VAContextID,
}

impl Session {
    /// Pictures go to (or are rebuilt in) `surfaces`.
    pub fn new(
        display: &Arc<Display>,
        way: Way,
        attributes: &[(VAConfigAttribType, u32)],
        size: (u32, u32),
        surfaces: &[Surface],
    ) -> Result<Self> {
        let mut attributes: Vec<_> = attributes
            .iter()
            .map(|&(type_, value)| VAConfigAttrib { type_, value })
            .collect();
        let mut session = Self {
            display: display.clone(),
            config: VA_INVALID_ID,
            context: VA_INVALID_ID,
        };
        let (va, raw) = (display.va, display.raw);
        let status = unsafe {
            va.vaCreateConfig(
                raw,
                way.profile,
                way.entrypoint,
                attributes.as_mut_ptr(),
                attributes.len() as c_int,
                &mut session.config,
            )
        };
        display.check(status).context("the GPU doesn't do that")?;
        let mut ids: Vec<_> = surfaces.iter().map(|surface| surface.id).collect();
        let status = unsafe {
            va.vaCreateContext(
                raw,
                session.config,
                size.0 as c_int,
                size.1 as c_int,
                VA_PROGRESSIVE as c_int,
                ids.as_mut_ptr(),
                ids.len() as c_int,
                &mut session.context,
            )
        };
        display
            .check(status)
            .context("the GPU doesn't take such pictures")?;
        Ok(session)
    }

    /// A buffer with something in it.
    pub fn buffer<T>(&self, kind: VABufferType, content: &T) -> Result<Buffer> {
        // SAFETY: it's as it's laid out in memory.
        let bytes = unsafe { slice::from_raw_parts((&raw const *content).cast(), size_of::<T>()) };
        self.buffer_of(kind, bytes)
    }

    pub fn buffer_of(&self, kind: VABufferType, bytes: &[u8]) -> Result<Buffer> {
        self.make_buffer(kind, bytes.len(), bytes.as_ptr())
    }

    /// An empty one.
    pub fn room(&self, kind: VABufferType, len: usize) -> Result<Buffer> {
        self.make_buffer(kind, len, ptr::null())
    }

    fn make_buffer(&self, kind: VABufferType, len: usize, from: *const u8) -> Result<Buffer> {
        let mut id = VA_INVALID_ID;
        let len = c_uint::try_from(len)?;
        let status = unsafe {
            // (It's only read from.)
            let from = from.cast_mut().cast();
            (self.display.va).vaCreateBuffer(
                self.display.raw,
                self.context,
                kind,
                len,
                1,
                from,
                &mut id,
            )
        };
        self.display
            .check(status)
            .context("the GPU takes no more")?;
        Ok(Buffer {
            display: self.display.clone(),
            id,
        })
    }

    /// What the encoder is told besides pictures.
    pub fn misc<T>(&self, kind: VAEncMiscParameterType, content: &T) -> Result<Buffer> {
        let mut bytes = Vec::with_capacity(size_of_val(&kind) + size_of::<T>());
        bytes.extend_from_slice(&kind.to_ne_bytes());
        const { assert!(mem::offset_of!(VAEncMiscParameterBuffer, data) == size_of::<u32>()) };
        // SAFETY: it's as it's laid out in memory.
        bytes.extend_from_slice(unsafe {
            slice::from_raw_parts((&raw const *content).cast::<u8>(), size_of::<T>())
        });
        self.buffer_of(VAEncMiscParameterBufferType, &bytes)
    }

    /// Has the GPU work on a picture by what's in these buffers, in that order.
    pub fn run(&self, surface: &Surface, buffers: &[&Buffer]) -> Result<()> {
        let (va, raw) = (self.display.va, self.display.raw);
        let mut ids: Vec<_> = buffers.iter().map(|buffer| buffer.id).collect();
        unsafe {
            let begun = va.vaBeginPicture(raw, self.context, surface.id);
            self.display.check(begun).context("beginning a picture")?;
            // (One at a time: some drivers go wrong otherwise.)
            let mut told = Ok(());
            for id in &mut ids {
                told = told.and(
                    self.display
                        .check(va.vaRenderPicture(raw, self.context, id, 1)),
                );
            }
            let ended = self.display.check(va.vaEndPicture(raw, self.context));
            told.and(ended).context("the GPU doesn't take the picture")
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let (va, raw) = (self.display.va, self.display.raw);
        unsafe {
            if self.context != VA_INVALID_ID {
                va.vaDestroyContext(raw, self.context);
            }
            if self.config != VA_INVALID_ID {
                va.vaDestroyConfig(raw, self.config);
            }
        }
    }
}

/// Something that the GPU's told, or tells.
pub struct Buffer {
    display: Arc<Display>,
    pub id: VABufferID,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { (self.display.va).vaDestroyBuffer(self.display.raw, self.id) };
    }
}

impl Buffer {
    /// Reads what was encoded: hands over each part of it, with what's said about it.
    pub fn read_coded(&self, mut take: impl FnMut(&[u8], u32)) -> Result<()> {
        let mapped = Mapped::new(&self.display, self.id)?;
        let mut next = mapped.at.cast::<VACodedBufferSegment>();
        while !next.is_null() {
            // SAFETY: the driver made a list of these, for as long as it's mapped.
            let segment = unsafe { &*next };
            if !segment.buf.is_null() {
                let len = segment.size as usize;
                take(
                    unsafe { slice::from_raw_parts(segment.buf.cast(), len) },
                    segment.status,
                );
            }
            next = segment.next.cast();
        }
        Ok(())
    }
}

/// No picture.
pub const NO_PICTURE: VAPictureHEVC = VAPictureHEVC {
    picture_id: VA_INVALID_ID,
    pic_order_cnt: 0,
    flags: VA_PICTURE_HEVC_INVALID,
    va_reserved: [0; 4],
};

/// What layers of [`Surface::share`] are.
pub const LUMA: u32 = fourcc(b"R8  ");
pub const CHROMA: u32 = fourcc(b"GR88");
