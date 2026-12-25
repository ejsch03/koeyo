//! Pictures of what's shared, as the desktop draws them.

pub use crate::kinds::capture::Target;
use super::{
    egl::{Context, Image, UNKNOWN_LAYOUT, fourcc, gl},
    gpu::{Gpu, Texture, Upload},
    outputs,
    pipewire::{Lease, Picture, Stream},
    portal,
};
use crate::lock;
use anyhow::{Context as _, Result};
use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

/// More pictures than that aren't kept in textures of their own, if they came through ordinary
/// memory.
const UPLOADS: usize = 6;

impl Target {
    /// What the user chose, as the desktop has it.
    fn session(self) -> Option<Arc<portal::Session>> {
        let (Self::Window(number) | Self::Screen(number)) = self;
        portal::find(number)
    }

    /// Whether it's still there.
    pub fn exists(self) -> bool {
        self.session().is_some_and(|session| !session.is_closed())
    }

    /// The desktop isn't to share it anymore.
    pub fn end(self) {
        let (Self::Window(number) | Self::Screen(number)) = self;
        portal::forget(number);
    }

    /// How many pictures per second the screen shows that it's on, or the fastest one, if nobody
    /// knows which one that is.
    pub fn refresh_rate(self) -> Option<u32> {
        let session = self.session()?;
        outputs::refresh_rate(session.position, session.size)
    }

    /// The GPU that captures and encodes it: `open`, if there's one.
    pub fn gpu(self, open: Option<Gpu>) -> Result<Gpu> {
        match open.filter(Gpu::works) {
            Some(gpu) => Ok(gpu),
            None => Gpu::new(),
        }
    }
}

/// Wakes the thread that waits for pictures.
#[derive(Clone, Default)]
pub struct Waker(Arc<(Mutex<bool>, Condvar)>);

impl Waker {
    pub fn new() -> Result<Self> {
        Ok(Self::default())
    }

    pub fn wake(&self) {
        *lock(&self.0.0) = true;
        self.0.1.notify_one();
    }

    /// Waits until it's woken, or has been since the last time.
    pub fn wait(&self, at_most: Duration) {
        let woken = lock(&self.0.0);
        let waited = (self.0.1).wait_timeout_while(woken, at_most, |woken| !*woken);
        *waited.unwrap_or_else(PoisonError::into_inner).0 = false;
    }
}

/// Whether the pointer can be left out of pictures. (The desktop is only asked once, before the
/// user chooses.)
pub const fn can_hide_pointer() -> bool {
    false
}

/// A picture of what's shared. It stays as it is while this lives.
pub struct Frame {
    pub texture: Texture,
    pub size: (u32, u32),
    /// How long ago it was drawn.
    pub age: Duration,
    /// The desktop draws nothing else there meanwhile.
    _lease: Option<Lease>,
}

impl Frame {
    /// One that's there already.
    #[cfg(test)]
    pub const fn of(texture: Texture, size: (u32, u32)) -> Self {
        Self {
            texture,
            size,
            age: Duration::ZERO,
            _lease: None,
        }
    }
}

/// Captures something that the user chose.
pub struct Capture {
    gpu: Gpu,
    session: Arc<portal::Session>,
    stream: Arc<Stream>,
    /// The places that pictures are in, by their numbers.
    images: Vec<(u64, Arc<Image>)>,
    /// What pictures are copied to that came through ordinary memory, with what they're for.
    uploads: Vec<(Upload, Arc<Image>)>,
    /// What does that, and which pixels and size it's for.
    context: Option<Arc<Mutex<Context>>>,
    uploaded: (u32, (u32, u32)),
}

impl Capture {
    /// `waker` is woken whenever there's something to [take](Self::take). (It comes as often as
    /// something changes: nobody has to say how often.)
    pub fn new(target: Target, gpu: &Gpu, _every: Duration, waker: &Waker) -> Result<Self> {
        let session = target.session().context("it isn't shared anymore")?;
        Self::of(session, gpu, waker)
    }

    fn of(session: Arc<portal::Session>, gpu: &Gpu, waker: &Waker) -> Result<Self> {
        let layouts = |pixels| {
            let mut layouts = gpu.display.layouts(pixels);
            if !layouts.is_empty() {
                layouts.push(UNKNOWN_LAYOUT);
            }
            layouts
        };
        let stream = Stream::new(session.open()?, session.node, layouts, waker)?;
        Ok(Self {
            gpu: gpu.clone(),
            session,
            stream,
            images: Vec::new(),
            uploads: Vec::new(),
            context: None,
            uploaded: Default::default(),
        })
    }

    /// (See [`can_hide_pointer`].)
    pub const fn show_pointer(&mut self, _show: bool) {}

    /// The newest picture, if there's one that wasn't taken yet.
    pub fn take(&mut self) -> Result<Option<Frame>> {
        let stream = self.stream.clone();
        self.images.retain(|(number, _)| stream.has(*number));
        let taken = stream.take(|picture| {
            let image = match picture.is_shared() {
                true => match self.import(picture) {
                    Ok(image) => Some(image),
                    Err(e) => {
                        tracing::warn!("captured pictures take the long way: {e:#}");
                        None
                    }
                },
                false => Some(self.upload(picture)?),
            };
            Ok(image.map(|image| (image, picture.size, picture.age)))
        })?;
        let Some((picture, lease)) = taken else {
            return Ok(None);
        };
        let Some((image, size, age)) = picture else {
            stream.use_memory();
            return Ok(None);
        };
        Ok(Some(Frame {
            texture: Texture {
                image,
                size,
                scaled: None,
            },
            size,
            age,
            _lease: lease,
        }))
    }

    /// One in the GPU's memory, where it is.
    fn import(&mut self, picture: &Picture) -> Result<Arc<Image>> {
        if let Some((_, image)) = self.images.iter().find(|(it, _)| *it == picture.number) {
            return Ok(image.clone());
        }
        let image = Arc::new(self.gpu.display.import(&picture.shared()?)?);
        self.images.push((picture.number, image.clone()));
        Ok(image)
    }

    /// A copy of one in ordinary memory.
    fn upload(&mut self, picture: &Picture) -> Result<Arc<Image>> {
        let what = (picture.pixels(), picture.room());
        if self.uploaded != what {
            self.uploads.clear();
            self.uploaded = what;
        }
        let context = match &self.context {
            Some(context) => context,
            None => self.context.insert(Upload::context(&self.gpu.display)?),
        };
        // One that nobody reads.
        let free = |(_, image): &(Upload, Arc<Image>)| Arc::strong_count(image) == 1;
        let place = match self.uploads.iter().position(free) {
            Some(place) => place,
            None => {
                let is_red_first = [fourcc(b"XB24"), fourcc(b"AB24")].contains(&what.0);
                let format = if is_red_first { gl::RGBA } else { gl::BGRA };
                let upload = Upload::new(context, format, what.1)?;
                let image = Arc::new(upload.image()?);
                if self.uploads.len() >= UPLOADS {
                    self.uploads.remove(0);
                }
                self.uploads.push((upload, image));
                self.uploads.len() - 1
            }
        };
        let (upload, image) = &self.uploads[place];
        let (pixels, pitch) = picture.memory()?;
        upload.fill(pixels, pitch)?;
        Ok(image.clone())
    }

    /// Whether nothing comes anymore: the window closed, or the user had the desktop end it.
    pub fn has_ended(&self) -> bool {
        self.session.is_closed() || self.stream.has_ended()
    }
}
