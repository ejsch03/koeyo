//! A GPU, to draw with (EGL), and to encode and decode video with (VA-API).

use super::{
    egl::{Context, Display, For, Image, Shared, gl},
    pipewire::Pointer,
    va,
};
use crate::lock;
use anyhow::{Context as _, Result, ensure};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// Who makes GPUs, as they call themselves.
const INTEL: u32 = 0x8086;
const AMD: u32 = 0x1002;
const NVIDIA: u32 = 0x10de;

/// A GPU. Any thread may use it.
#[derive(Clone)]
pub struct Gpu {
    /// Where images are, for who draws.
    pub display: Arc<Display>,
    pub video: Arc<va::Display>,
    pub is_nvidia: bool,
    pub is_intel: bool,
    /// What it's called.
    pub name: String,
    /// The file that it's used through.
    node: Arc<Path>,
}

impl PartialEq for Gpu {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.display, &other.display) && Arc::ptr_eq(&self.video, &other.video)
    }
}

impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name, self.node.display())
    }
}

/// A GPU that's there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Found {
    /// Not the one that the computer starts with.
    is_other: bool,
    /// The file that it's used through.
    node: PathBuf,
    maker: u32,
}

/// All there are, the one that the computer starts with first.
fn find() -> Result<Vec<Found>> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/sys/class/drm").context("looking for GPUs")? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("renderD") {
            continue;
        }
        let about = |what| fs::read_to_string(entry.path().join("device").join(what));
        let maker = about("vendor").unwrap_or_default();
        found.push(Found {
            is_other: about("boot_vga").is_ok_and(|it| it.trim() == "0"),
            node: Path::new("/dev/dri").join(name),
            maker: u32::from_str_radix(maker.trim().trim_start_matches("0x"), 16).unwrap_or(0),
        });
    }
    found.sort();
    Ok(found)
}

/// Those that were opened, for as long as someone uses them: it takes a while.
static OPEN: Mutex<Vec<Gpu>> = Mutex::new(Vec::new());

impl Gpu {
    /// Something that shares: a GPU that can encode, the one that draws the desktop if that can.
    pub fn new() -> Result<Self> {
        let mut why = None;
        for found in find()? {
            match Self::open(&found) {
                Ok(gpu) if super::encoder::way(&gpu).is_some() => return Ok(gpu),
                Ok(gpu) => {
                    let e = anyhow::anyhow!("{} doesn't encode HEVC", gpu.name);
                    why = why.or(Some(e));
                }
                Err(e) => why = why.or(Some(e)),
            }
        }
        Err(why.context("there's no GPU")?)
    }

    /// All there are that can do video.
    #[cfg(test)]
    pub fn all() -> Result<Vec<Self>> {
        let open = |found: &Found| {
            Self::open(found)
                .inspect_err(|e| eprintln!("{}: {e:#}", found.node.display()))
                .ok()
        };
        Ok(find()?.iter().filter_map(open).collect())
    }

    /// Those that can do video, for what `display` shows: the one it's on comes first. They're
    /// only opened when they're asked for.
    pub fn for_display(display: &Arc<Display>) -> Result<impl Iterator<Item = Result<Self>>> {
        let on = display.node();
        let mut found = find()?;
        found.sort_by_key(|gpu| Some(&gpu.node) != on.as_ref());
        let display = display.clone();
        Ok(found
            .into_iter()
            .map(move |found| Self::with(&found, display.clone())))
    }

    /// Whether it can still be used.
    pub fn works(&self) -> bool {
        self.node.exists()
    }

    fn open(found: &Found) -> Result<Self> {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        // Only those that someone else has too.
        open.retain(|gpu| Arc::strong_count(&gpu.video) > 1);
        if let Some(gpu) = open.iter().find(|gpu| *gpu.node == *found.node) {
            return Ok(gpu.clone());
        }
        let gpu = Self::with(found, Arc::new(Display::of_gpu(&found.node)?))?;
        open.push(gpu.clone());
        Ok(gpu)
    }

    fn with(found: &Found, display: Arc<Display>) -> Result<Self> {
        let video = va::Display::open(&found.node)?;
        let name = match found.maker {
            INTEL => "Intel's GPU".into(),
            AMD => "AMD's GPU".into(),
            NVIDIA => "NVIDIA's GPU".into(),
            maker => format!("a GPU ({maker:#x})"),
        };
        // Drivers tell more: "Mesa Gallium driver 26.3.2 for AMD Radeon RX 6700 XT (...)", or
        // "Intel iHD driver for Intel(R) Gen Graphics - 26.3.5 ()".
        let told = video.driver.split_once(" for ").map(|(_, told)| told);
        let told = told.and_then(|told| told.split([')', '(']).next());
        Ok(Self {
            display,
            is_nvidia: found.maker == NVIDIA,
            is_intel: found.maker == INTEL,
            name: match told.map(str::trim) {
                Some(told) if found.maker != INTEL && !told.is_empty() => told.into(),
                _ => name,
            },
            node: found.node.as_path().into(),
            video,
        })
    }
}

/// A picture in a GPU's memory, in red, green and blue. Any thread may read it.
#[derive(Clone)]
pub struct Texture {
    pub image: Arc<Image>,
    /// How much of it is a picture, from the top left.
    pub size: (u32, u32),
    /// Whoever reads it draws the pointer over it, if that isn't in it already...
    pub pointer: Option<Arc<Pointer>>,
    /// ...and makes it this large, if that's not all there is to do.
    pub scaled: Option<(u32, u32)>,
}

impl Texture {
    pub fn new(image: Image, size: (u32, u32)) -> Self {
        Self {
            image: Arc::new(image),
            size,
            pointer: None,
            scaled: None,
        }
    }

    /// One in memory that the GPU shares with whoever drew it.
    pub fn of(display: &Arc<Display>, shared: &Shared) -> Result<Self> {
        Ok(Self::new(display.import(shared)?, shared.size))
    }
}

/// A texture that's filled from ordinary memory.
pub struct Upload {
    context: Arc<Mutex<Context>>,
    raw: u32,
    /// OpenGL's name for how its pixels are laid out there, with 8 bits for each color.
    format: u32,
    size: (u32, u32),
}

impl Upload {
    /// What makes them, for one thread or several.
    pub fn context(display: &Arc<Display>) -> Result<Arc<Mutex<Context>>> {
        let context = Context::new(display, For::Textures)?;
        Ok(Arc::new(Mutex::new(context)))
    }

    pub fn new(context: &Arc<Mutex<Context>>, format: u32, size: (u32, u32)) -> Result<Self> {
        // (Only these have to be told how many bits there are.)
        let inside = match format {
            gl::RED => gl::R8,
            gl::RG => gl::RG8,
            other => other,
        };
        let entered = lock(context);
        let gl = entered.enter(None)?;
        let raw = gl.new_texture(gl::NEAREST);
        let (width, height) = (size.0 as i32, size.1 as i32);
        let (nothing, bits) = (std::ptr::null(), gl::UNSIGNED_BYTE);
        unsafe {
            let (to, inside) = (gl::TEXTURE_2D, inside as i32);
            (gl.glTexImage2D)(to, 0, inside, width, height, 0, format, bits, nothing);
        }
        gl.check("making a texture")?;
        Ok(Self {
            context: context.clone(),
            raw,
            format,
            size,
        })
    }

    /// For others to read.
    pub fn image(&self) -> Result<Image> {
        lock(&self.context).enter(None)?.image_of(self.raw)
    }

    /// Fills it, with so many bytes for each row. Others may read it when this returns.
    pub fn fill(&self, pixels: &[u8], pitch: usize) -> Result<()> {
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let each = match self.format {
            gl::RED => 1,
            gl::RG => 2,
            _ => 4,
        };
        let fits = pitch.is_multiple_of(each) && pitch >= width * each;
        let needed = pitch * height.saturating_sub(1) + width * each;
        ensure!(fits && pixels.len() >= needed, "there are too few pixels");
        let context = lock(&self.context);
        let gl = context.enter(None)?;
        unsafe {
            (gl.glBindTexture)(gl::TEXTURE_2D, self.raw);
            (gl.glPixelStorei)(gl::UNPACK_ALIGNMENT, 1);
            (gl.glPixelStorei)(gl::UNPACK_ROW_LENGTH, (pitch / each) as i32);
            (gl.glTexSubImage2D)(
                gl::TEXTURE_2D,
                0,
                0,
                0,
                width as i32,
                height as i32,
                self.format,
                gl::UNSIGNED_BYTE,
                pixels.as_ptr().cast(),
            );
            (gl.glFinish)();
        }
        gl.check("filling a texture")
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if let Ok(gl) = lock(&self.context).enter(None) {
            gl.forget(self.raw);
        }
    }
}
