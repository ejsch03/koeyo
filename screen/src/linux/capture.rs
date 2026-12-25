//! Pictures of what's shared, as the desktop draws them.

use super::{
    egl::{Context, Image, UNKNOWN_LAYOUT, fourcc, gl},
    gpu::{Gpu, Texture, Upload},
    outputs,
    pipewire::{Lease, Picture, Pointer, Stream},
    portal,
};
pub use crate::kinds::capture::Target;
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
    pub(super) fn session(self) -> Option<Arc<portal::Session>> {
        let (Self::Window(number) | Self::Screen(number)) = self;
        portal::find(number)
    }

    /// Whether a viewer can be let control it, if the user allows that when the desktop asks.
    pub fn can_be_controlled(self) -> bool {
        self.session()
            .is_some_and(|session| session.can_be_controlled)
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

/// Whether the pointer can be left out of pictures, for the viewer's own to be in its place: nobody
/// here knows what it stands for, only how it looks.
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
    _lease: Option<Arc<Lease>>,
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
    /// The pointer, if the desktop leaves that to us, and the last picture, for when only the
    /// pointer moves.
    pointer: Option<Arc<Pointer>>,
    last: Option<(Texture, Option<Arc<Lease>>)>,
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
        // (A screen without a monitor becomes as large as what's asked for here, so it has to be
        // what it has already.)
        let size = session.position.and_then(outputs::size).or(session.size);
        let size = size.and_then(|(width, height)| {
            let side = |side: i32| u32::try_from(side).ok().filter(|side| *side > 0);
            side(width).zip(side(height))
        });
        let stream = Stream::new(session.open()?, session.node, size, layouts, waker)?;
        Ok(Self {
            gpu: gpu.clone(),
            session,
            stream,
            images: Vec::new(),
            uploads: Vec::new(),
            context: None,
            uploaded: Default::default(),
            pointer: None,
            last: None,
        })
    }

    /// (It always is: see [`can_hide_pointer`].)
    pub const fn show_pointer(&mut self, _show: bool) {}

    /// The newest picture, if there's one that wasn't taken yet.
    pub fn take(&mut self) -> Result<Option<Frame>> {
        let stream = self.stream.clone();
        let pointer = stream.pointer().map(Arc::new);
        let points = pointer.is_some();
        self.pointer = pointer.or(self.pointer.take());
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
            return Ok(self
                .last
                .clone()
                .filter(|_| points)
                .map(|(texture, lease)| {
                    let size = texture.size;
                    self.tell_pointer(size);
                    Frame {
                        size,
                        texture: Texture {
                            pointer: self.pointer.clone(),
                            ..texture
                        },
                        age: Duration::ZERO,
                        _lease: lease,
                    }
                }));
        };
        let Some((image, size, age)) = picture else {
            stream.use_memory();
            return Ok(None);
        };
        let texture = Texture {
            image,
            size,
            pointer: self.pointer.clone(),
            scaled: None,
        };
        let lease = lease.map(Arc::new);
        self.last = Some((texture.clone(), lease.clone()));
        self.tell_pointer(size);
        Ok(Some(Frame {
            texture,
            size,
            age,
            _lease: lease,
        }))
    }

    /// Whoever lets a viewer control it goes by the pointer, too.
    fn tell_pointer(&self, size: (u32, u32)) {
        let Some(pointer) = &self.pointer else { return };
        let share = |at: i32, length: u32| {
            let last = i64::from(length.max(2)) - 1;
            (i64::from(at).clamp(0, last) * i64::from(u16::MAX) / last) as u16
        };
        let at = (share(pointer.at.0, size.0), share(pointer.at.1, size.1));
        *lock(&self.session.pointer) = Some((pointer.shows, at));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::{
        egl::{Context, For},
        portal::{Kind, Session},
    };
    use std::time::Instant;

    /// Needs someone who chooses what to share in the desktop's dialog. `DUMP` is where the last
    /// picture goes, `WINDOW` is for a window instead of a screen, and `MEMORY` for the long way.
    #[test]
    #[ignore = "someone has to choose what's shared"]
    fn what_is_chosen_is_captured() {
        let has = |name| std::env::var(name).is_ok();
        let kind = if has("WINDOW") {
            Kind::Window
        } else {
            Kind::Screen
        };
        let Some(session) = Session::ask(kind).unwrap() else {
            panic!("they'd rather not");
        };
        eprintln!("{:?} {:?}", session.position, session.size);
        let rate = outputs::refresh_rate(session.position, session.size);
        let session = Arc::new(session);
        let gpu = Gpu::new().unwrap();
        let waker = Waker::new().unwrap();
        let mut capture = Capture::of(session.clone(), &gpu, &waker).unwrap();
        if has("MEMORY") {
            capture.stream.use_memory();
        }
        let (mut count, mut late, mut last) = (0, Duration::ZERO, None);
        let mut shared = 0;
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(4) && !capture.has_ended() {
            waker.wait(Duration::from_millis(100));
            if let Some(frame) = capture.take().unwrap() {
                count += 1;
                late += frame.age;
                shared += u32::from(frame._lease.is_some());
                last = Some(frame);
            }
        }
        let ended = capture.has_ended();
        let late = late.checked_div(count).unwrap_or_default();
        let size = last.as_ref().map(|frame| frame.size);
        eprintln!(
            "{count} pictures of {size:?} ({shared} of them stayed in the GPU's memory), \
             {late:?} old, of a screen with {rate:?} Hz, ended: {ended}"
        );
        let frame = last.expect("there was none");
        if let Ok(path) = std::env::var("DUMP") {
            let context = Context::new(&gpu.display, For::Textures).unwrap();
            let gl = context.enter(None).unwrap();
            let texture = gl.texture_of(&frame.texture.image, gl::NEAREST).unwrap();
            let target = gl.target(texture).unwrap();
            let (width, height) = frame.size;
            let pixels = gl.read(target, frame.size, gl::RGBA).unwrap();
            std::fs::write(format!("{path}-{width}x{height}.rgba"), pixels).unwrap();
        }
    }
}
