//! EGL and OpenGL ES: what draws on Linux, whoever made the GPU. Both are loaded when they're
//! first needed.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use libloading::Library;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    mem,
    ops::Deref,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    ptr,
    sync::{Arc, OnceLock},
};

/// Part of an image in memory that the GPU and others share.
#[derive(Debug)]
pub struct Plane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub pitch: u32,
}

/// An image that the GPU and others share, without a copy (a "DMA-BUF").
#[derive(Debug)]
pub struct Shared {
    pub size: (u32, u32),
    /// What its pixels are like, as `drm_fourcc.h` has it.
    pub format: u32,
    /// How they're laid out. That's [`UNKNOWN_LAYOUT`] if only the driver knows.
    pub modifier: u64,
    pub planes: Vec<Plane>,
}

/// `DRM_FORMAT_MOD_INVALID`
pub const UNKNOWN_LAYOUT: u64 = 0x00ff_ffff_ffff_ffff;

/// What pixels are like, as `drm_fourcc.h` has it: four letters.
pub const fn fourcc(name: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*name)
}

type Handle = *mut c_void;

const EXTENSIONS: c_int = 0x3055;
const NONE: c_int = 0x3038;
const HEIGHT: c_int = 0x3056;
const WIDTH: c_int = 0x3057;
const RED_SIZE: c_int = 0x3024;
const GREEN_SIZE: c_int = 0x3023;
const BLUE_SIZE: c_int = 0x3022;
const ALPHA_SIZE: c_int = 0x3021;
const SURFACE_TYPE: c_int = 0x3033;
const WINDOW_BIT: c_int = 0x0004;
const RENDERABLE_TYPE: c_int = 0x3040;
const OPENGL_ES3_BIT: c_int = 0x0040;
const NATIVE_VISUAL_ID: c_int = 0x302e;
const OPENGL_ES_API: c_uint = 0x30a0;
const CONTEXT_MAJOR_VERSION: c_int = 0x3098;
const CONTEXT_MINOR_VERSION: c_int = 0x30fb;
const GL_TEXTURE_2D: c_uint = 0x30b1;
const LINUX_DMA_BUF: c_uint = 0x3270;
const LINUX_DRM_FOURCC: c_int = 0x3271;
const PLANES: [[c_int; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327a, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344a],
];
const PLATFORM_DEVICE: c_uint = 0x313f;
const PLATFORM_WAYLAND: c_uint = 0x31d8;
const PLATFORM_X11: c_uint = 0x31d5;
const DEVICE: c_int = 0x322c;
const DRM_RENDER_NODE_FILE: c_int = 0x3377;

/// Declares a table of functions, which is filled in by asking for each by its name.
macro_rules! functions {
    ($(#[$about:meta])* $table:ident: $($name:ident: fn($($arg:ty),*) $(-> $result:ty)?,)*) => {
        $(#[$about])*
        #[allow(non_snake_case)]
        pub struct $table {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $result)?,)*
        }

        impl $table {
            fn load(find: impl Fn(&CStr) -> Option<Handle>) -> Result<Self> {
                Ok(Self {
                    $($name: {
                        let name = CString::new(stringify!($name))?;
                        let found = find(&name).with_context(|| format!("there's no {name:?}"))?;
                        // SAFETY: that's how the standard declares it.
                        unsafe { mem::transmute::<Handle, unsafe extern "C" fn($($arg),*) $(-> $result)?>(found) }
                    },)*
                })
            }
        }
    };
}

pub(super) use functions;

functions! {
    /// What's needed of EGL.
    Egl:
    eglGetError: fn() -> c_int,
    eglInitialize: fn(Handle, *mut c_int, *mut c_int) -> c_uint,
    eglQueryString: fn(Handle, c_int) -> *const c_char,
    eglBindAPI: fn(c_uint) -> c_uint,
    eglChooseConfig: fn(Handle, *const c_int, *mut Handle, c_int, *mut c_int) -> c_uint,
    eglGetConfigAttrib: fn(Handle, Handle, c_int, *mut c_int) -> c_uint,
    eglCreateContext: fn(Handle, Handle, Handle, *const c_int) -> Handle,
    eglDestroyContext: fn(Handle, Handle) -> c_uint,
    eglCreateWindowSurface: fn(Handle, Handle, Handle, *const c_int) -> Handle,
    eglDestroySurface: fn(Handle, Handle) -> c_uint,
    eglMakeCurrent: fn(Handle, Handle, Handle, Handle) -> c_uint,
    eglSwapInterval: fn(Handle, c_int) -> c_uint,
    eglSwapBuffers: fn(Handle, Handle) -> c_uint,
    eglGetPlatformDisplayEXT: fn(c_uint, Handle, *const c_int) -> Handle,
    eglCreateImageKHR: fn(Handle, Handle, c_uint, Handle, *const c_int) -> Handle,
    eglDestroyImageKHR: fn(Handle, Handle) -> c_uint,
}

functions! {
    /// What's needed of OpenGL ES.
    Gl:
    glGetError: fn() -> c_uint,
    glGetString: fn(c_uint) -> *const c_char,
    glGenTextures: fn(c_int, *mut c_uint),
    glDeleteTextures: fn(c_int, *const c_uint),
    glActiveTexture: fn(c_uint),
    glBindTexture: fn(c_uint, c_uint),
    glTexParameteri: fn(c_uint, c_uint, c_int),
    glTexStorage2D: fn(c_uint, c_int, c_uint, c_int, c_int),
    glTexImage2D: fn(c_uint, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint, *const c_void),
    glTexSubImage2D: fn(c_uint, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint, *const c_void),
    glPixelStorei: fn(c_uint, c_int),
    glEGLImageTargetTexture2DOES: fn(c_uint, Handle),
    glGenFramebuffers: fn(c_int, *mut c_uint),
    glDeleteFramebuffers: fn(c_int, *const c_uint),
    glBindFramebuffer: fn(c_uint, c_uint),
    glFramebufferTexture2D: fn(c_uint, c_uint, c_uint, c_uint, c_int),
    glCheckFramebufferStatus: fn(c_uint) -> c_uint,
    glViewport: fn(c_int, c_int, c_int, c_int),
    glEnable: fn(c_uint),
    glDisable: fn(c_uint),
    glScissor: fn(c_int, c_int, c_int, c_int),
    glClearColor: fn(f32, f32, f32, f32),
    glClear: fn(c_uint),
    glBlendFunc: fn(c_uint, c_uint),
    glCreateShader: fn(c_uint) -> c_uint,
    glShaderSource: fn(c_uint, c_int, *const *const c_char, *const c_int),
    glCompileShader: fn(c_uint),
    glGetShaderiv: fn(c_uint, c_uint, *mut c_int),
    glGetShaderInfoLog: fn(c_uint, c_int, *mut c_int, *mut c_char),
    glDeleteShader: fn(c_uint),
    glCreateProgram: fn() -> c_uint,
    glAttachShader: fn(c_uint, c_uint),
    glLinkProgram: fn(c_uint),
    glGetProgramiv: fn(c_uint, c_uint, *mut c_int),
    glGetProgramInfoLog: fn(c_uint, c_int, *mut c_int, *mut c_char),
    glDeleteProgram: fn(c_uint),
    glUseProgram: fn(c_uint),
    glGetUniformLocation: fn(c_uint, *const c_char) -> c_int,
    glUniform1i: fn(c_int, c_int),
    glUniform1f: fn(c_int, f32),
    glUniform2f: fn(c_int, f32, f32),
    glUniform2i: fn(c_int, c_int, c_int),
    glUniform4i: fn(c_int, c_int, c_int, c_int, c_int),
    glUniform4fv: fn(c_int, c_int, *const f32),
    glDrawArrays: fn(c_uint, c_int, c_int),
    glReadPixels: fn(c_int, c_int, c_int, c_int, c_uint, c_uint, *mut c_void),
    glFinish: fn(),
}

/// OpenGL ES' numbers, as its standard has them.
pub mod gl {
    use std::ffi::c_uint;

    pub const TEXTURE_2D: c_uint = 0x0de1;
    pub const TEXTURE0: c_uint = 0x84c0;
    pub const TEXTURE_MIN_FILTER: c_uint = 0x2801;
    pub const TEXTURE_MAG_FILTER: c_uint = 0x2800;
    pub const TEXTURE_WRAP_S: c_uint = 0x2802;
    pub const TEXTURE_WRAP_T: c_uint = 0x2803;
    pub const NEAREST: c_uint = 0x2600;
    pub const LINEAR: c_uint = 0x2601;
    pub const CLAMP_TO_EDGE: c_uint = 0x812f;
    pub const RED: c_uint = 0x1903;
    pub const RG: c_uint = 0x8227;
    pub const RGBA: c_uint = 0x1908;
    pub const R8: c_uint = 0x8229;
    pub const RG8: c_uint = 0x822b;
    pub const RGBA8: c_uint = 0x8058;
    pub const RGBA16F: c_uint = 0x881a;
    pub const BGRA: c_uint = 0x80e1;
    pub const UNSIGNED_BYTE: c_uint = 0x1401;
    pub const UNPACK_ROW_LENGTH: c_uint = 0x0cf2;
    pub const UNPACK_ALIGNMENT: c_uint = 0x0cf5;
    pub const PACK_ALIGNMENT: c_uint = 0x0d05;
    pub const FRAMEBUFFER: c_uint = 0x8d40;
    pub const COLOR_ATTACHMENT0: c_uint = 0x8ce0;
    pub const FRAMEBUFFER_COMPLETE: c_uint = 0x8cd5;
    pub const COLOR_BUFFER_BIT: c_uint = 0x4000;
    pub const SCISSOR_TEST: c_uint = 0x0c11;
    pub const BLEND: c_uint = 0x0be2;
    pub const ZERO: c_uint = 0;
    pub const SRC_ALPHA: c_uint = 0x0302;
    pub const TRIANGLES: c_uint = 0x0004;
    pub const VERTEX_SHADER: c_uint = 0x8b31;
    pub const FRAGMENT_SHADER: c_uint = 0x8b30;
    pub const COMPILE_STATUS: c_uint = 0x8b81;
    pub const LINK_STATUS: c_uint = 0x8b82;
    pub const RENDERER: c_uint = 0x1f01;
}

/// What was loaded.
struct Loaded {
    egl: Egl,
    gl: Gl,
    find: unsafe extern "C" fn(*const c_char) -> Handle,
    /// It stays, as the functions are in it.
    _library: Library,
}

fn load() -> Result<Loaded> {
    // SAFETY: loading it does nothing but set it up.
    let library = unsafe { Library::new("libEGL.so.1") }.context("there's no EGL")?;
    // SAFETY: that's how the standard declares it.
    let find: unsafe extern "C" fn(*const c_char) -> Handle =
        *unsafe { library.get(b"eglGetProcAddress\0")? };
    let get = |name: &CStr| {
        // SAFETY: as above. (Some only find extensions by it, so the library is asked too.)
        let found = unsafe { find(name.as_ptr()) };
        if !found.is_null() {
            return Some(found);
        }
        let found = unsafe { library.get::<Handle>(name.to_bytes_with_nul()) };
        found.ok().map(|found| *found)
    };
    Ok(Loaded {
        egl: Egl::load(get)?,
        gl: Gl::load(get)?,
        find,
        _library: library,
    })
}

fn loaded() -> Result<&'static Loaded> {
    static LOADED: OnceLock<Result<Loaded, String>> = OnceLock::new();
    let loaded = LOADED.get_or_init(|| load().map_err(|e| format!("{e:#}")));
    loaded.as_ref().map_err(|e| anyhow!("{e}"))
}

/// A function that not every EGL has. Its type is up to the caller.
fn extension(name: &CStr) -> Result<Handle> {
    let found = unsafe { (loaded()?.find)(name.as_ptr()) };
    ensure!(!found.is_null(), "EGL has no {name:?}");
    Ok(found)
}

fn egl() -> Result<&'static Egl> {
    Ok(&loaded()?.egl)
}

/// What went wrong last on this thread.
fn error(egl: &Egl) -> String {
    format!("EGL error {:#x}", unsafe { (egl.eglGetError)() })
}

/// GPUs, as EGL knows them.
fn devices() -> Result<Vec<Handle>> {
    type Query = unsafe extern "C" fn(c_int, *mut Handle, *mut c_int) -> c_uint;
    // SAFETY: that's how the extension declares it.
    let query: Query = unsafe { mem::transmute(extension(c"eglQueryDevicesEXT")?) };
    let mut devices = [ptr::null_mut(); 16];
    let mut count = 0;
    let found = unsafe { query(devices.len() as c_int, devices.as_mut_ptr(), &mut count) };
    ensure!(found != 0, "EGL lists no GPUs");
    Ok(devices[..count as usize].to_vec())
}

/// The file that programs draw and encode with a GPU through.
fn render_node(device: Handle) -> Option<PathBuf> {
    type Query = unsafe extern "C" fn(Handle, c_int) -> *const c_char;
    // SAFETY: that's how the extension declares it.
    let query: Query = unsafe { mem::transmute(extension(c"eglQueryDeviceStringEXT").ok()?) };
    let path = unsafe { query(device, DRM_RENDER_NODE_FILE) };
    if path.is_null() {
        // (There's none, and that's no error for whoever asks next.)
        unsafe { (egl().ok()?.eglGetError)() };
        return None;
    }
    let path = unsafe { CStr::from_ptr(path) };
    Some(PathBuf::from(path.to_str().ok()?))
}

/// Loads it, if it isn't yet.
pub fn prepare() -> Result<()> {
    loaded().map(drop)
}

/// What a GPU draws to, or for: textures only, or a system's windows.
pub struct Display {
    raw: Handle,
    extensions: String,
}

// SAFETY: EGL's functions may be called from any thread.
unsafe impl Send for Display {}
unsafe impl Sync for Display {}

impl Display {
    /// For textures, on the GPU with that file.
    pub fn of_gpu(node: &Path) -> Result<Self> {
        let device = devices()?
            .into_iter()
            .find(|device| render_node(*device).is_some_and(|found| found == node))
            .with_context(|| format!("EGL doesn't know {}", node.display()))?;
        Self::open(PLATFORM_DEVICE, device)
    }

    /// For windows on Wayland, given a `wl_display`.
    ///
    /// # Safety
    /// The connection must last as long as the program.
    pub unsafe fn of_wayland(connection: *mut c_void) -> Result<Self> {
        Self::open(PLATFORM_WAYLAND, connection)
    }

    /// For windows on X11, given Xlib's `Display`.
    ///
    /// # Safety
    /// The connection must last as long as the program.
    pub unsafe fn of_x11(connection: *mut c_void) -> Result<Self> {
        Self::open(PLATFORM_X11, connection)
    }

    fn open(platform: c_uint, of: Handle) -> Result<Self> {
        let egl = egl()?;
        let (mut major, mut minor) = (0, 0);
        unsafe {
            let raw = (egl.eglGetPlatformDisplayEXT)(platform, of, ptr::null());
            ensure!(!raw.is_null(), "{}", error(egl));
            let ready = (egl.eglInitialize)(raw, &mut major, &mut minor);
            ensure!(ready != 0, "EGL doesn't start: {}", error(egl));
            let extensions = (egl.eglQueryString)(raw, EXTENSIONS);
            ensure!(!extensions.is_null(), "{}", error(egl));
            let extensions = CStr::from_ptr(extensions).to_string_lossy().into_owned();
            tracing::debug!(major, minor, "EGL is ready");
            Ok(Self { raw, extensions })
        }
    }

    fn has(&self, extension: &str) -> bool {
        self.extensions.split(' ').any(|has| has == extension)
    }

    /// The file of the GPU that draws there, if that's known.
    pub fn node(&self) -> Option<PathBuf> {
        type Query = unsafe extern "C" fn(Handle, c_int, *mut isize) -> c_uint;
        // SAFETY: that's how the extension declares it.
        let query: Query = unsafe { mem::transmute(extension(c"eglQueryDisplayAttribEXT").ok()?) };
        let mut device = 0;
        let found = unsafe { query(self.raw, DEVICE, &mut device) } != 0;
        found.then(|| render_node(device as Handle)).flatten()
    }

    /// The layouts that images with such pixels may have, to draw from them.
    pub fn layouts(&self, format: u32) -> Vec<u64> {
        type Query =
            unsafe extern "C" fn(Handle, c_int, c_int, *mut u64, *mut c_uint, *mut c_int) -> c_uint;
        if !self.has("EGL_EXT_image_dma_buf_import_modifiers") {
            return Vec::new();
        }
        let Ok(query) = extension(c"eglQueryDmaBufModifiersEXT") else {
            return Vec::new();
        };
        // SAFETY: that's how the extension declares it.
        let query: Query = unsafe { mem::transmute(query) };
        let format = format as c_int;
        let mut count = 0;
        let (none, only_external) = (ptr::null_mut(), ptr::null_mut());
        unsafe { query(self.raw, format, 0, none, only_external, &mut count) };
        let mut all = vec![0; count.max(0) as usize];
        let mut external = vec![0; all.len()];
        let (to, special) = (all.as_mut_ptr(), external.as_mut_ptr());
        let found = unsafe { query(self.raw, format, count, to, special, &mut count) };
        if found == 0 {
            return Vec::new();
        }
        // (Some can't be ordinary textures.)
        let ordinary = all.into_iter().zip(external).take(count.max(0) as usize);
        let ordinary = ordinary.filter(|(_, external)| *external == 0);
        ordinary.map(|(modifier, _)| modifier).collect()
    }

    /// Has the GPU draw from (or to) an image that it shares with others.
    pub fn import(self: &Arc<Self>, shared: &Shared) -> Result<Image> {
        let egl = egl()?;
        let (width, height) = shared.size;
        let mut attributes = vec![
            WIDTH,
            width as c_int,
            HEIGHT,
            height as c_int,
            LINUX_DRM_FOURCC,
            shared.format as c_int,
        ];
        ensure!(shared.planes.len() <= PLANES.len(), "too many planes");
        for (plane, [fd, offset, pitch, low, high]) in shared.planes.iter().zip(PLANES) {
            attributes.extend([fd, plane.fd.as_raw_fd()]);
            attributes.extend([offset, plane.offset as c_int]);
            attributes.extend([pitch, plane.pitch as c_int]);
            if shared.modifier != UNKNOWN_LAYOUT {
                attributes.extend([low, shared.modifier as u32 as c_int]);
                attributes.extend([high, (shared.modifier >> 32) as c_int]);
            }
        }
        attributes.push(NONE);
        let none = ptr::null_mut();
        let raw = unsafe {
            (egl.eglCreateImageKHR)(self.raw, none, LINUX_DMA_BUF, none, attributes.as_ptr())
        };
        ensure!(
            !raw.is_null(),
            "the GPU doesn't take the image ({:#x}, {:#x}): {}",
            shared.format,
            shared.modifier,
            error(egl)
        );
        Ok(Image {
            display: self.clone(),
            raw,
        })
    }

    /// How windows are drawn to: 8 bits for each color and for how much of it shows. `visual`
    /// is X11's number for that, if it has to have one.
    fn window_config(&self, visual: Option<c_int>) -> Result<Handle> {
        let fits = |id| visual.is_none_or(|visual| visual == id);
        let mut configs = self.window_configs(visual.is_none())?.into_iter();
        let config = configs.find(|(_, id)| fits(*id));
        Ok(config.context("there's no way to draw to such windows")?.0)
    }

    /// The numbers that X11 has for how windows can be drawn to.
    pub fn visuals(&self) -> Result<Vec<u32>> {
        let configs = self.window_configs(false)?.into_iter();
        Ok(configs
            .filter_map(|(_, id)| u32::try_from(id).ok())
            .collect())
    }

    /// The ways to draw to windows with 8 bits for each color, and X11's numbers for them.
    fn window_configs(&self, see_through: bool) -> Result<Vec<(Handle, c_int)>> {
        let egl = egl()?;
        let wanted = [
            SURFACE_TYPE,
            WINDOW_BIT,
            RENDERABLE_TYPE,
            OPENGL_ES3_BIT,
            RED_SIZE,
            8,
            GREEN_SIZE,
            8,
            BLUE_SIZE,
            8,
            ALPHA_SIZE,
            if see_through { 8 } else { 0 },
            NONE,
        ];
        let mut configs = [ptr::null_mut(); 1024];
        let mut count = 0;
        let most = configs.len() as c_int;
        let found = unsafe {
            let to = configs.as_mut_ptr();
            (egl.eglChooseConfig)(self.raw, wanted.as_ptr(), to, most, &mut count)
        };
        ensure!(found != 0 && count > 0, "there's no way to draw to windows");
        let get = |config: Handle, what: c_int| {
            let mut value = 0;
            unsafe { (egl.eglGetConfigAttrib)(self.raw, config, what, &mut value) };
            value
        };
        // (More bits come first in the list.)
        let configs = configs[..count as usize].iter().copied();
        let configs = configs.filter(|config| get(*config, RED_SIZE) == 8);
        Ok(configs
            .map(|config| (config, get(config, NATIVE_VISUAL_ID)))
            .collect())
    }
}

/// An image that's shared, for the GPU to draw from or to.
pub struct Image {
    display: Arc<Display>,
    raw: Handle,
}

// SAFETY: as for the display.
unsafe impl Send for Image {}
unsafe impl Sync for Image {}

impl Drop for Image {
    fn drop(&mut self) {
        if let Ok(egl) = egl() {
            unsafe { (egl.eglDestroyImageKHR)(self.display.raw, self.raw) };
        }
    }
}

/// What it takes to draw. Any thread may use it, though one at a time.
pub struct Context {
    display: Arc<Display>,
    raw: Handle,
    /// How windows are drawn to, if they are.
    config: Handle,
}

// SAFETY: it's only current while [`Current`] lives, which stays on its thread.
unsafe impl Send for Context {}

/// What a context is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum For {
    Textures,
    Windows,
    /// Those that have this "visual".
    X11Windows(c_int),
}

impl Context {
    pub fn new(display: &Arc<Display>, what: For) -> Result<Self> {
        let egl = egl()?;
        let config = match what {
            For::Windows => display.window_config(None)?,
            For::X11Windows(visual) => display.window_config(Some(visual))?,
            For::Textures => ptr::null_mut(),
        };
        if config.is_null() {
            let needed = ["EGL_KHR_no_config_context", "EGL_KHR_surfaceless_context"];
            for extension in needed {
                ensure!(display.has(extension), "EGL has no {extension}");
            }
        }
        let attributes = [CONTEXT_MAJOR_VERSION, 3, CONTEXT_MINOR_VERSION, 1, NONE];
        let raw = unsafe {
            (egl.eglBindAPI)(OPENGL_ES_API);
            (egl.eglCreateContext)(display.raw, config, ptr::null_mut(), attributes.as_ptr())
        };
        ensure!(!raw.is_null(), "the GPU can't draw: {}", error(egl));
        Ok(Self {
            display: display.clone(),
            raw,
            config,
        })
    }

    pub const fn display(&self) -> &Arc<Display> {
        &self.display
    }

    /// Makes a window something to draw to. `native` is a `wl_egl_window`, or points to X11's
    /// number for the window.
    ///
    /// # Safety
    /// It must be one, and last longer than what's returned.
    pub unsafe fn window(&self, native: Handle) -> Result<Window> {
        let egl = egl()?;
        // (Through the older function, X11's number is handed over as it is.)
        let raw = unsafe {
            (egl.eglCreateWindowSurface)(self.display.raw, self.config, native, ptr::null())
        };
        ensure!(!raw.is_null(), "can't draw to the window: {}", error(egl));
        Ok(Window {
            display: self.display.clone(),
            raw,
        })
    }

    /// Has the calling thread draw with it, to a window or only to textures.
    pub fn enter(&self, window: Option<&Window>) -> Result<Current<'_>> {
        let loaded = loaded()?;
        let egl = &loaded.egl;
        let surface = window.map_or(ptr::null_mut(), |window| window.raw);
        // (Which API contexts are of is up to the thread.)
        let entered = unsafe {
            (egl.eglBindAPI)(OPENGL_ES_API);
            (egl.eglMakeCurrent)(self.display.raw, surface, surface, self.raw)
        };
        ensure!(entered != 0, "can't draw: {}", error(egl));
        Ok(Current {
            context: self,
            gl: &loaded.gl,
        })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Ok(egl) = egl() {
            unsafe { (egl.eglDestroyContext)(self.display.raw, self.raw) };
        }
    }
}

/// A window that's drawn to.
pub struct Window {
    display: Arc<Display>,
    raw: Handle,
}

// SAFETY: as for the context.
unsafe impl Send for Window {}

impl Window {
    /// Shows what was drawn, without waiting for the screen. (It has to be current.)
    pub fn show(&self) -> Result<()> {
        let egl = egl()?;
        unsafe {
            (egl.eglSwapInterval)(self.display.raw, 0);
            let shown = (egl.eglSwapBuffers)(self.display.raw, self.raw);
            ensure!(shown != 0, "can't show the picture: {}", error(egl));
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Ok(egl) = egl() {
            unsafe { (egl.eglDestroySurface)(self.display.raw, self.raw) };
        }
    }
}

/// While this lives, its thread draws with a context. OpenGL's functions are called through it.
pub struct Current<'a> {
    context: &'a Context,
    gl: &'static Gl,
}

impl Deref for Current<'_> {
    type Target = Gl;

    fn deref(&self) -> &Gl {
        self.gl
    }
}

impl Drop for Current<'_> {
    fn drop(&mut self) {
        if let Ok(egl) = egl() {
            let none = ptr::null_mut();
            unsafe { (egl.eglMakeCurrent)(self.context.display.raw, none, none, none) };
        }
    }
}

impl Current<'_> {
    /// What the GPU is called.
    pub fn renderer(&self) -> String {
        let name = unsafe { (self.glGetString)(gl::RENDERER) };
        match name.is_null() {
            true => String::new(),
            false => unsafe { CStr::from_ptr(name) }.to_string_lossy().into(),
        }
    }

    /// Fails if something went wrong since the last time.
    pub fn check(&self, what: &str) -> Result<()> {
        match unsafe { (self.glGetError)() } {
            0 => Ok(()),
            code => bail!("{what}: OpenGL error {code:#x}"),
        }
    }

    /// A texture that's read as it is between its texels, or smoothly.
    pub fn new_texture(&self, filter: c_uint) -> c_uint {
        let mut texture = 0;
        unsafe {
            (self.glGenTextures)(1, &mut texture);
            (self.glBindTexture)(gl::TEXTURE_2D, texture);
            for (what, value) in [
                (gl::TEXTURE_MIN_FILTER, filter),
                (gl::TEXTURE_MAG_FILTER, filter),
                (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE),
                (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE),
            ] {
                (self.glTexParameteri)(gl::TEXTURE_2D, what, value as c_int);
            }
        }
        texture
    }

    /// A texture of an image that's shared.
    pub fn texture_of(&self, image: &Image, filter: c_uint) -> Result<c_uint> {
        let texture = self.new_texture(filter);
        unsafe { (self.glEGLImageTargetTexture2DOES)(gl::TEXTURE_2D, image.raw) };
        self.check("reading the image")
            .inspect_err(|_| self.forget(texture))?;
        Ok(texture)
    }

    /// An empty texture.
    pub fn texture(&self, format: c_uint, size: (u32, u32), filter: c_uint) -> Result<c_uint> {
        let texture = self.new_texture(filter);
        let (width, height) = (size.0 as c_int, size.1 as c_int);
        unsafe { (self.glTexStorage2D)(gl::TEXTURE_2D, 1, format, width, height) };
        self.check("making a texture")
            .inspect_err(|_| self.forget(texture))?;
        Ok(texture)
    }

    /// What others may read a texture as, too.
    pub fn image_of(&self, texture: c_uint) -> Result<Image> {
        let egl = egl()?;
        let (display, none) = (self.context.display(), [NONE]);
        let name = ptr::without_provenance_mut(texture as usize);
        let raw = unsafe {
            let context = self.context.raw;
            (egl.eglCreateImageKHR)(display.raw, context, GL_TEXTURE_2D, name, none.as_ptr())
        };
        ensure!(!raw.is_null(), "can't share the texture: {}", error(egl));
        Ok(Image {
            display: display.clone(),
            raw,
        })
    }

    pub fn forget(&self, texture: c_uint) {
        unsafe { (self.glDeleteTextures)(1, &texture) };
    }

    /// What draws to a texture.
    pub fn target(&self, texture: c_uint) -> Result<c_uint> {
        let mut target = 0;
        let status = unsafe {
            (self.glGenFramebuffers)(1, &mut target);
            (self.glBindFramebuffer)(gl::FRAMEBUFFER, target);
            (self.glFramebufferTexture2D)(
                gl::FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                texture,
                0,
            );
            (self.glCheckFramebufferStatus)(gl::FRAMEBUFFER)
        };
        if status != gl::FRAMEBUFFER_COMPLETE {
            self.forget_target(target);
            bail!("the GPU doesn't draw to such textures ({status:#x})");
        }
        Ok(target)
    }

    pub fn forget_target(&self, target: c_uint) {
        unsafe { (self.glDeleteFramebuffers)(1, &target) };
    }

    /// Has the shader with this number read a texture.
    pub fn bind(&self, number: u32, texture: c_uint) {
        unsafe {
            (self.glActiveTexture)(gl::TEXTURE0 + number);
            (self.glBindTexture)(gl::TEXTURE_2D, texture);
        }
    }

    fn shader(&self, kind: c_uint, source: &str) -> Result<c_uint> {
        unsafe {
            let shader = (self.glCreateShader)(kind);
            let (text, len) = (source.as_ptr().cast::<c_char>(), source.len() as c_int);
            (self.glShaderSource)(shader, 1, &text, &len);
            (self.glCompileShader)(shader);
            let mut done = 0;
            (self.glGetShaderiv)(shader, gl::COMPILE_STATUS, &mut done);
            if done == 0 {
                let log =
                    read_log(|len, used, to| (self.glGetShaderInfoLog)(shader, len, used, to));
                (self.glDeleteShader)(shader);
                bail!("a shader is wrong: {log}");
            }
            Ok(shader)
        }
    }

    /// What draws everywhere, by a fragment shader. It has `corner`, from 0 to 1 across what's
    /// drawn to and from the bottom up, if it asks for that.
    pub fn program(&self, fragments: &str) -> Result<c_uint> {
        /// One triangle that covers everything.
        const COVER: &str = "#version 310 es
            out highp vec2 corner;
            void main() {
                corner = vec2(gl_VertexID >> 1, gl_VertexID & 1) * 2.0;
                gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
            }";
        let cover = self.shader(gl::VERTEX_SHADER, COVER)?;
        let fragments = self.shader(gl::FRAGMENT_SHADER, fragments);
        unsafe {
            let program = (self.glCreateProgram)();
            (self.glAttachShader)(program, cover);
            (self.glDeleteShader)(cover);
            let fragments = fragments.inspect_err(|_| (self.glDeleteProgram)(program))?;
            (self.glAttachShader)(program, fragments);
            (self.glDeleteShader)(fragments);
            (self.glLinkProgram)(program);
            let mut done = 0;
            (self.glGetProgramiv)(program, gl::LINK_STATUS, &mut done);
            if done == 0 {
                let log =
                    read_log(|len, used, to| (self.glGetProgramInfoLog)(program, len, used, to));
                (self.glDeleteProgram)(program);
                bail!("shaders don't fit together: {log}");
            }
            Ok(program)
        }
    }

    /// Where a program has a variable that it's told.
    pub fn variable(&self, program: c_uint, name: &CStr) -> c_int {
        unsafe { (self.glGetUniformLocation)(program, name.as_ptr()) }
    }

    /// Draws by the program in use, to that part of a target. (0 is the window.)
    pub fn draw(&self, target: c_uint, (x, y): (i32, i32), size: (u32, u32)) {
        unsafe {
            (self.glBindFramebuffer)(gl::FRAMEBUFFER, target);
            (self.glViewport)(x, y, size.0 as c_int, size.1 as c_int);
            (self.glDrawArrays)(gl::TRIANGLES, 0, 3);
        }
    }

    /// Reads what was drawn to a target with this many bytes for each pixel, from the top. Slow,
    /// so it's for tests and small pictures.
    pub fn read(&self, target: c_uint, size: (u32, u32), format: c_uint) -> Result<Vec<u8>> {
        let each = match format {
            gl::RED => 1,
            gl::RG => 2,
            _ => 4,
        };
        // (OpenGL ES only promises this one, but all have the others.)
        let mut pixels = vec![0; (size.0 * size.1) as usize * each];
        unsafe {
            (self.glBindFramebuffer)(gl::FRAMEBUFFER, target);
            (self.glPixelStorei)(gl::PACK_ALIGNMENT, 1);
            (self.glReadPixels)(
                0,
                0,
                size.0 as c_int,
                size.1 as c_int,
                format,
                gl::UNSIGNED_BYTE,
                pixels.as_mut_ptr().cast(),
            );
        }
        self.check("reading what was drawn")?;
        Ok(pixels)
    }
}

/// Reads what a compiler has to say.
fn read_log(read: impl Fn(c_int, *mut c_int, *mut c_char)) -> String {
    let mut log = vec![0u8; 4096];
    let mut used = 0;
    read(log.len() as c_int, &mut used, log.as_mut_ptr().cast());
    log.truncate(used.max(0) as usize);
    String::from_utf8_lossy(&log).trim().into()
}
