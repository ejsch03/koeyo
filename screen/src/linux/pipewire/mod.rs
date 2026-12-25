//! PipeWire, which passes on pictures of what's shared, from the desktop that draws them.
//!
//! They stay in the GPU's memory if the desktop and the GPU here agree on how they're laid out
//! there. If not, they go through ordinary memory, which takes longer.

#[allow(non_upper_case_globals)] // they're PipeWire's
mod pod;
mod sys;

use super::egl::{Plane, Shared, UNKNOWN_LAYOUT, fourcc};
use crate::{capture::Waker, lock};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use pod::{Object, Pod, properties};
use std::{
    ffi::{CStr, c_char, c_void},
    os::fd::{BorrowedFd, IntoRawFd, OwnedFd},
    ptr::{self, NonNull},
    slice,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use sys::*;

/// What pixels may be like, the desktop's usual ones first: what PipeWire and `drm_fourcc.h` call
/// them. The latter goes by numbers whose lowest byte comes first in memory.
pub const FORMATS: [(u32, u32); 4] = [
    (SPA_VIDEO_FORMAT_BGRx, fourcc(b"XR24")),
    (SPA_VIDEO_FORMAT_BGRA, fourcc(b"AR24")),
    (SPA_VIDEO_FORMAT_RGBx, fourcc(b"XB24")),
    (SPA_VIDEO_FORMAT_RGBA, fourcc(b"AB24")),
];

/// The largest pointer that there's room for, how large it usually is, and the smallest.
const POINTERS: [u32; 3] = [64, 1, 1024];

/// How many pictures there may be at once: one is drawn, one is the newest, and some are read.
const BUFFERS: [i32; 3] = [6, 3, 10];

/// Loads the library, once.
fn library() -> Result<&'static PipeWire> {
    static LOADED: OnceLock<Result<PipeWire, String>> = OnceLock::new();
    let loaded = LOADED.get_or_init(|| {
        // SAFETY: it's PipeWire, whose functions are as its headers declare them. It takes no
        // arguments, and stays loaded.
        unsafe {
            let library = PipeWire::new("libpipewire-0.3.so.0").map_err(|e| e.to_string())?;
            library.pw_init(ptr::null_mut(), ptr::null_mut());
            Ok(library)
        }
    });
    loaded
        .as_ref()
        .map_err(|e| anyhow!("PipeWire isn't there: {e}"))
}

/// What pictures are like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    size: (u32, u32),
    /// As `drm_fourcc.h` has it.
    pixels: u32,
    /// How they're laid out in the GPU's memory, if that's where they are.
    modifier: Option<u64>,
}

/// A place for a picture that PipeWire has. The number is only ever that one's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buffer {
    raw: NonNull<pw_buffer>,
    number: u64,
}

/// How a pointer looks: red, green, blue and how much of it covers what's below, row after row.
/// (The colors are as much less as it's see-through.)
#[derive(Debug, PartialEq, Eq)]
pub struct Drawing {
    pub size: (u32, u32),
    pub pixels: Vec<u8>,
}

/// The pointer, where the desktop doesn't draw it into the pictures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pointer {
    /// Whether it's there: apps may hide it, and it may be elsewhere.
    pub shows: bool,
    /// Where it is on the picture, and how far that's from the top left of the drawing.
    pub at: (i32, i32),
    pub inside: (i32, i32),
    pub drawing: Option<Arc<Drawing>>,
}

#[derive(Default)]
struct State {
    format: Option<Format>,
    /// If the desktop tells of it, and whether that's news.
    pointer: Option<Pointer>,
    pointed: bool,
    buffers: Vec<Buffer>,
    /// How many there have been.
    count: u64,
    newest: Option<Buffer>,
    /// It was there.
    began: bool,
    ended: bool,
    failed: Option<String>,
}

/// What PipeWire's thread uses, too.
struct Told {
    library: &'static PipeWire,
    stream: *mut pw_stream,
    state: Mutex<State>,
    waker: Waker,
}

/// Pictures of something that's shared, as they come.
pub struct Stream {
    library: &'static PipeWire,
    thread: *mut pw_thread_loop,
    context: *mut pw_context,
    core: *mut pw_core,
    /// These stay where they are, as PipeWire knows them by that.
    told: Box<Told>,
    hook: Box<spa_hook>,
    /// What's shared is this large, as far as anybody knows.
    size: (u32, u32),
}

// SAFETY: PipeWire's functions are only called while its thread is locked, or before it starts
// and after it ends.
unsafe impl Send for Stream {}
unsafe impl Sync for Stream {}

/// Someone reads a picture: its place isn't drawn to until this is dropped.
pub struct Lease {
    stream: Arc<Stream>,
    buffer: Buffer,
}

// SAFETY: it's only used while PipeWire's thread is locked.
unsafe impl Send for Lease {}
unsafe impl Sync for Lease {}

/// The newest picture, for as long as it's looked at.
pub struct Picture<'a> {
    format: Format,
    buffer: &'a spa_buffer,
    /// Which place it's in. Those that are gone don't come back.
    pub number: u64,
    /// How much of it is a picture, from the top left.
    pub size: (u32, u32),
    /// How long ago it was drawn.
    pub age: Duration,
}

impl Picture<'_> {
    /// What it's like, as `drm_fourcc.h` has it.
    pub const fn pixels(&self) -> u32 {
        self.format.pixels
    }

    /// The size of what's in memory.
    pub const fn room(&self) -> (u32, u32) {
        self.format.size
    }

    /// Whether it's in the GPU's memory.
    pub fn is_shared(&self) -> bool {
        self.parts()
            .first()
            .is_some_and(|part| part.type_ == SPA_DATA_DmaBuf)
    }

    fn parts(&self) -> &[spa_data] {
        // SAFETY: that's how many there are.
        unsafe { list(self.buffer.datas, self.buffer.n_datas) }
    }

    /// Where it is in the GPU's memory.
    pub fn shared(&self) -> Result<Shared> {
        let plane = |part: &spa_data| {
            // SAFETY: each has one, and has the file open for as long as it's there.
            let (chunk, fd) = unsafe {
                let chunk = part.chunk.as_ref().context("there's no picture")?;
                (chunk, BorrowedFd::borrow_raw(part.fd as i32))
            };
            Ok(Plane {
                fd: fd.try_clone_to_owned()?,
                offset: chunk.offset,
                pitch: chunk.stride as u32,
            })
        };
        Ok(Shared {
            size: self.format.size,
            format: self.format.pixels,
            modifier: self.format.modifier.unwrap_or(UNKNOWN_LAYOUT),
            planes: self.parts().iter().map(plane).collect::<Result<_>>()?,
        })
    }

    /// Its pixels in ordinary memory, and how many bytes there are for each row.
    pub fn memory(&self) -> Result<(&[u8], usize)> {
        let part = self.parts().first().context("there's no picture")?;
        // SAFETY: each has one, and as much memory as it says.
        let (memory, chunk) = unsafe {
            let chunk = part.chunk.as_ref().context("there's no picture")?;
            (list(part.data.cast::<u8>(), part.maxsize), chunk)
        };
        let pixels = memory.get(chunk.offset as usize..).unwrap_or_default();
        ensure!(!pixels.is_empty(), "the picture isn't in memory");
        let pitch = match chunk.stride {
            0 => self.format.size.0 as usize * 4,
            pitch => usize::try_from(pitch).context("the picture is upside down")?,
        };
        Ok((pixels, pitch))
    }
}

/// What a pointer and a length stand for.
///
/// # Safety
/// They must be right, if it's not null.
unsafe fn list<'a, T>(first: *const T, len: u32) -> &'a [T] {
    match first.is_null() {
        true => &[],
        // SAFETY: that's up to the caller.
        false => unsafe { slice::from_raw_parts(first, len as usize) },
    }
}

impl Stream {
    /// Receives what's shared as `node`, from the PipeWire at the other end of `fd`. It has that
    /// `size`, if that's known. In the GPU's memory, pictures may be laid out in the ways that
    /// `layouts` returns, for each of [`FORMATS`]. Whenever there's a new one, or it ends, `waker` is woken.
    pub fn new(
        fd: OwnedFd,
        node: u32,
        size: Option<(u32, u32)>,
        layouts: impl Fn(u32) -> Vec<u64>,
        waker: &Waker,
    ) -> Result<Arc<Self>> {
        const ABOUT: &CStr = c"media.type=Video media.category=Capture media.role=Screen";
        let library = library()?;
        // SAFETY: all of it is checked, and goes in the reverse order (see `drop`).
        unsafe {
            let thread = library.pw_thread_loop_new(c"koeyo screen".as_ptr(), ptr::null());
            ensure!(!thread.is_null(), "PipeWire has no thread");
            let mut stream = Self {
                library,
                thread,
                context: ptr::null_mut(),
                core: ptr::null_mut(),
                told: Box::new(Told {
                    library,
                    stream: ptr::null_mut(),
                    state: Mutex::default(),
                    waker: waker.clone(),
                }),
                hook: Box::default(),
                size: size.unwrap_or((1920, 1080)),
            };
            let looping = library.pw_thread_loop_get_loop(thread);
            stream.context = library.pw_context_new(looping, ptr::null_mut(), 0);
            ensure!(!stream.context.is_null(), "PipeWire doesn't start");
            // (The file is PipeWire's from here on.)
            let fd = fd.into_raw_fd();
            stream.core = library.pw_context_connect_fd(stream.context, fd, ptr::null_mut(), 0);
            ensure!(!stream.core.is_null(), "PipeWire doesn't answer");
            let about = library.pw_properties_new_string(ABOUT.as_ptr());
            let raw = library.pw_stream_new(stream.core, c"koeyo".as_ptr(), about);
            ensure!(!raw.is_null(), "PipeWire makes no stream");
            stream.told.stream = raw;
            let told = (&raw mut *stream.told).cast();
            library.pw_stream_add_listener(raw, &mut *stream.hook, &EVENTS, told);

            let offers = offers(stream.size, &layouts);
            let mut offers: Vec<_> = offers.iter().map(Object::as_ptr).collect();
            let connected = library.pw_stream_connect(
                raw,
                SPA_DIRECTION_INPUT,
                node,
                PW_STREAM_FLAG_AUTOCONNECT
                    | PW_STREAM_FLAG_MAP_BUFFERS
                    | PW_STREAM_FLAG_DONT_RECONNECT,
                offers.as_mut_ptr(),
                offers.len() as u32,
            );
            ensure!(
                connected >= 0,
                "what's shared isn't in PipeWire ({connected})"
            );
            let started = library.pw_thread_loop_start(thread);
            ensure!(started >= 0, "PipeWire's thread doesn't start ({started})");
            Ok(Arc::new(stream))
        }
    }

    /// Does something while PipeWire's thread doesn't.
    fn locked<T>(&self, what: impl FnOnce() -> T) -> T {
        // SAFETY: it's there as long as this. (It isn't called by that thread itself.)
        unsafe { self.library.pw_thread_loop_lock(self.thread) };
        let result = what();
        // SAFETY: as above.
        unsafe { self.library.pw_thread_loop_unlock(self.thread) };
        result
    }

    /// Has the newest picture read, if there's one that wasn't yet. If it's in the GPU's memory,
    /// it stays there as it is for as long as someone has what comes with it.
    pub fn take<T>(
        self: &Arc<Self>,
        read: impl FnOnce(&Picture) -> Result<T>,
    ) -> Result<Option<(T, Option<Lease>)>> {
        self.locked(|| {
            let mut state = lock(&self.told.state);
            if let Some(why) = state.failed.take() {
                bail!("the desktop stopped sharing it: {why}");
            }
            let (Some(buffer), Some(format)) = (state.newest.take(), state.format) else {
                return Ok(None);
            };
            drop(state);
            let lease = Lease {
                stream: self.clone(),
                buffer,
            };
            // SAFETY: it's there while PipeWire's thread is locked.
            let picture = unsafe { self.told.picture(buffer, format) };
            let result = match &picture {
                Some(picture) => read(picture).map(|it| Some((it, picture.is_shared()))),
                None => Ok(None),
            };
            match result {
                Ok(Some((it, true))) => Ok(Some((it, Some(lease)))),
                other => {
                    lease.end();
                    Ok(other?.map(|(it, _)| (it, None)))
                }
            }
        })
    }

    /// The pointer, if it moved or changed since the last time.
    pub fn pointer(&self) -> Option<Pointer> {
        let mut state = lock(&self.told.state);
        let is_news = std::mem::take(&mut state.pointed);
        state.pointer.clone().filter(|_| is_news)
    }

    /// Whether pictures still come to that place.
    pub fn has(&self, number: u64) -> bool {
        let state = lock(&self.told.state);
        state.buffers.iter().any(|buffer| buffer.number == number)
    }

    /// From now on, pictures go through ordinary memory.
    pub fn use_memory(&self) {
        let offers = offers(self.size, &|_| Vec::new());
        self.locked(|| self.told.tell(&offers));
    }

    pub fn has_ended(&self) -> bool {
        lock(&self.told.state).ended
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: nobody has any of it anymore, once the thread stopped.
        unsafe {
            self.library.pw_thread_loop_stop(self.thread);
            if !self.told.stream.is_null() {
                self.library.pw_stream_destroy(self.told.stream);
            }
            if !self.core.is_null() {
                self.library.pw_core_disconnect(self.core);
            }
            if !self.context.is_null() {
                self.library.pw_context_destroy(self.context);
            }
            self.library.pw_thread_loop_destroy(self.thread);
        }
    }
}

impl Lease {
    /// The same as dropping it, while PipeWire's thread is locked.
    fn end(self) {
        self.stream.told.give_back(self.buffer);
        let this = std::mem::ManuallyDrop::new(self);
        // SAFETY: it's never used again, nor dropped a second time.
        drop(unsafe { ptr::read(&this.stream) });
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.stream
            .locked(|| self.stream.told.give_back(self.buffer));
    }
}

/// What pictures may be like: in the GPU's memory above all, and else in ordinary memory.
///
/// The desktop knows how large they are. But a screen that only exists to be shared (KDE has those)
/// becomes as large as what's said first here.
fn offers(own: (u32, u32), layouts: &impl Fn(u32) -> Vec<u64>) -> Vec<Object> {
    /// Larger than any screen.
    const MOST: u32 = 16_384;
    let offer = |format, modifiers: Option<Vec<u64>>| {
        let mut about = vec![
            (SPA_FORMAT_mediaType, 0, Pod::Id(SPA_MEDIA_TYPE_video)),
            (SPA_FORMAT_mediaSubtype, 0, Pod::Id(SPA_MEDIA_SUBTYPE_raw)),
            (SPA_FORMAT_VIDEO_format, 0, Pod::Id(format)),
        ];
        if let Some(modifiers) = modifiers {
            let flags = SPA_POD_PROP_FLAG_MANDATORY | SPA_POD_PROP_FLAG_DONT_FIXATE;
            let modifiers = modifiers.into_iter().map(|it| Pod::Long(it as i64));
            let modifiers = Pod::OneOf(modifiers.collect());
            about.push((SPA_FORMAT_VIDEO_modifier, flags, modifiers));
        }
        let size = |width, height| Pod::Rectangle(width, height);
        let sizes = [size(own.0, own.1), size(1, 1), size(MOST, MOST)];
        // (0 is for "whenever something changes".)
        let speeds = [0, 0, 1000].map(|fps| Pod::Fraction(fps, 1));
        about.push((SPA_FORMAT_VIDEO_size, 0, Pod::Range(Box::new(sizes))));
        about.push((SPA_FORMAT_VIDEO_framerate, 0, Pod::Range(Box::new(speeds))));
        Object::new(SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat, &about)
    };
    let shared = FORMATS.iter().filter_map(|&(format, pixels)| {
        let layouts = layouts(pixels);
        (!layouts.is_empty()).then(|| offer(format, Some(layouts)))
    });
    shared
        .chain(FORMATS.iter().map(|&(format, _)| offer(format, None)))
        .collect()
}

impl Told {
    /// Tells the other end something. (While PipeWire's thread is locked, or on it.)
    fn tell(&self, what: &[Object]) {
        let mut what: Vec<_> = what.iter().map(Object::as_ptr).collect();
        // SAFETY: the stream is there as long as this, and they're as PipeWire has them.
        let told = unsafe {
            let (first, len) = (what.as_mut_ptr(), what.len() as u32);
            self.library
                .pw_stream_update_params(self.stream, first, len)
        };
        if told < 0 {
            tracing::warn!("PipeWire doesn't take what pictures may be like ({told})");
        }
    }

    /// The other end may draw there again, if the place is still there. (While PipeWire's thread
    /// is locked, or on it.)
    fn give_back(&self, buffer: Buffer) {
        if lock(&self.state).buffers.contains(&buffer) {
            // SAFETY: it's the stream's.
            unsafe { (self.library).pw_stream_queue_buffer(self.stream, buffer.raw.as_ptr()) };
        }
    }

    /// Takes note of the pointer, if that comes with a picture. (Or without one.) Returns whether
    /// it's another than before.
    ///
    /// # Safety
    /// As for [`Self::picture`].
    unsafe fn follow_pointer(&self, buffer: NonNull<pw_buffer>) -> bool {
        // SAFETY: PipeWire says how many there are, and what they are.
        let new = unsafe {
            let raw = buffer.as_ref().buffer.as_ref();
            let about = raw.map_or(&[][..], |raw| list(raw.metas, raw.n_metas));
            let about = about.iter().find(|it| it.type_ == SPA_META_Cursor);
            about.and_then(|it| memory(it))
        };
        let Some(told) = new else { return false };
        let mut state = lock(&self.state);
        let before = state.pointer.take();
        let new = pointed(told, before.as_ref());
        let is_news = before.as_ref() != new.as_ref();
        state.pointer = new.or(before);
        state.pointed |= is_news;
        is_news
    }

    /// What's in a place, if that's a picture.
    ///
    /// # Safety
    /// PipeWire's thread must be locked for as long as it's used, and the place must be there.
    unsafe fn picture(&self, buffer: Buffer, format: Format) -> Option<Picture<'_>> {
        // SAFETY: PipeWire says how many there are of each, and what they are.
        unsafe {
            let raw = buffer.raw.as_ref().buffer.as_ref()?;
            let about = list(raw.metas, raw.n_metas);
            let first = list(raw.datas, raw.n_datas).first()?;
            let chunk = first.chunk.as_ref()?;
            let is_shared = first.type_ == SPA_DATA_DmaBuf;
            // (With a new pointer only, some have no picture.)
            let is_empty = chunk.size == 0 && !is_shared;
            if chunk.flags as u32 & SPA_CHUNK_FLAG_CORRUPTED != 0 || is_empty {
                return None;
            }
            let header = meta::<spa_meta_header>(about, SPA_META_Header);
            if header.is_some_and(|it| it.flags & SPA_META_HEADER_FLAG_CORRUPTED != 0) {
                return None;
            }
            // Some keep more memory than a window needs.
            let crop = meta::<spa_meta_region>(about, SPA_META_VideoCrop);
            let crop = crop.map(|it| it.region).filter(|it| it.position.x == 0);
            let crop = crop.filter(|it| it.position.y == 0 && it.size.width > 0);
            let size = crop.filter(|it| it.size.height > 0).map(|it| it.size);
            let size = size.map_or(format.size, |it| {
                (it.width.min(format.size.0), it.height.min(format.size.1))
            });
            let drawn = header.map(|it| it.pts).filter(|at| *at > 0);
            Some(Picture {
                format,
                buffer: raw,
                number: buffer.number,
                size,
                age: drawn.map(age).unwrap_or_default(),
            })
        }
    }
}

/// How long ago this was, by the clock that desktops go by. (If it isn't that one, it's no time.)
fn age(at: i64) -> Duration {
    /// More than that, and it's another clock.
    const MOST: Duration = Duration::from_secs(1);
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let now = now.tv_sec as i64 * 1_000_000_000 + now.tv_nsec as i64;
    let age = u64::try_from(now - at).map(Duration::from_nanos);
    age.ok().filter(|age| *age < MOST).unwrap_or_default()
}

/// What the desktop says of the pointer, given how that was before. `None` if that's nothing.
fn pointed(told: &[u8], before: Option<&Pointer>) -> Option<Pointer> {
    let about: spa_meta_cursor = read(told, 0)?;
    let before = before.cloned().unwrap_or_default();
    if about.id == 0 {
        // (Where it was, it may be again.)
        return Some(Pointer {
            shows: false,
            ..before
        });
    }
    let drawing = match about.bitmap_offset as usize {
        // It looks as before.
        0 => before.drawing,
        offset => drawing(told, offset).map(Arc::new),
    };
    Some(Pointer {
        shows: drawing.is_some(),
        at: (about.position.x, about.position.y),
        inside: (about.hotspot.x, about.hotspot.y),
        drawing,
    })
}

/// The pointer's looks, unless it has none.
fn drawing(told: &[u8], offset: usize) -> Option<Drawing> {
    let about: spa_meta_bitmap = read(told, offset)?;
    let (width, height) = (about.size.width as usize, about.size.height as usize);
    let pitch = usize::try_from(about.stride).ok()?;
    if width == 0 || height == 0 || pitch < width * 4 {
        return None;
    }
    let is_blue_first = match about.format {
        SPA_VIDEO_FORMAT_BGRA => true,
        SPA_VIDEO_FORMAT_RGBA => false,
        _ => return None,
    };
    let from = told.get(offset.checked_add(about.offset as usize)?..)?;
    let mut pixels = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        pixels.extend_from_slice(from.get(row * pitch..)?.get(..width * 4)?);
    }
    if is_blue_first {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
    }
    Some(Drawing {
        size: (about.size.width, about.size.height),
        pixels,
    })
}

/// One of PipeWire's plain structures, from that far into some memory.
fn read<T: Copy + Plain>(from: &[u8], offset: usize) -> Option<T> {
    let from = from.get(offset..)?.get(..size_of::<T>())?;
    // SAFETY: there's as much, and it may be anything.
    Some(unsafe { from.as_ptr().cast::<T>().read_unaligned() })
}

/// Whatever is in memory, it's one of these.
trait Plain {}
impl Plain for spa_meta_cursor {}
impl Plain for spa_meta_bitmap {}

/// What's in memory for something that comes with a picture.
///
/// # Safety
/// It must be as PipeWire has it.
unsafe fn memory(about: &spa_meta) -> Option<&[u8]> {
    // SAFETY: that's up to the caller.
    (!about.data.is_null()).then(|| unsafe { list(about.data.cast::<u8>(), about.size) })
}

/// What comes with a picture, if it does.
///
/// # Safety
/// `T` must be what this kind is.
unsafe fn meta<T: Copy>(about: &[spa_meta], kind: u32) -> Option<T> {
    let it = about.iter().find(|it| it.type_ == kind)?;
    let fits = it.size as usize >= size_of::<T>() && !it.data.is_null();
    // SAFETY: that's up to the caller.
    fits.then(|| unsafe { it.data.cast::<T>().read_unaligned() })
}

static EVENTS: pw_stream_events = pw_stream_events {
    version: PW_VERSION_STREAM_EVENTS,
    destroy: None,
    state_changed: Some(state_changed),
    control_info: None,
    io_changed: None,
    param_changed: Some(param_changed),
    add_buffer: Some(add_buffer),
    remove_buffer: Some(remove_buffer),
    process: Some(process),
    drained: None,
    command: None,
    trigger_done: None,
};

/// # Safety
/// Only for what PipeWire calls: it passes on what it got.
unsafe fn told<'a>(data: *mut c_void) -> &'a Told {
    // SAFETY: that lasts longer than the stream.
    unsafe { &*data.cast::<Told>() }
}

unsafe extern "C" fn state_changed(
    data: *mut c_void,
    _: pw_stream_state,
    now: pw_stream_state,
    why: *const c_char,
) {
    // SAFETY: PipeWire calls this.
    let told = unsafe { told(data) };
    let mut state = lock(&told.state);
    match now {
        PW_STREAM_STATE_ERROR => {
            // SAFETY: it's a text, if there's one.
            let why = (!why.is_null()).then(|| unsafe { CStr::from_ptr(why) });
            let why = why.unwrap_or(c"nobody knows why").to_string_lossy();
            // Once it was there, that's how PipeWire says that it isn't anymore. (It's something
            // else if both ends don't agree on what pictures are like.)
            match state.began && !why.contains("format") {
                true => state.ended = true,
                false => state.failed = Some(why.into()),
            }
        }
        PW_STREAM_STATE_UNCONNECTED => state.ended |= state.began,
        PW_STREAM_STATE_PAUSED | PW_STREAM_STATE_STREAMING => state.began = true,
        _ => return,
    }
    drop(state);
    told.waker.wake();
}

/// The other end says what pictures are like.
unsafe extern "C" fn param_changed(data: *mut c_void, id: u32, param: *const spa_pod) {
    if id != SPA_PARAM_Format {
        return;
    }
    // SAFETY: PipeWire calls this.
    let (told, about) = unsafe { (told(data), properties(param)) };
    let get = |key| {
        about
            .iter()
            .find(|(it, ..)| *it == key)
            .map(|(.., pod)| pod)
    };
    let pixels = match get(SPA_FORMAT_VIDEO_format) {
        Some(Pod::Id(format)) => FORMATS.iter().find(|(known, _)| known == format),
        _ => None,
    };
    let modifier = match get(SPA_FORMAT_VIDEO_modifier) {
        Some(Pod::Long(modifier)) => Some(*modifier as u64),
        _ => None,
    };
    let format = match (get(SPA_FORMAT_VIDEO_size), pixels) {
        (Some(Pod::Rectangle(width, height)), Some((_, pixels))) => Some(Format {
            size: (*width, *height),
            pixels: *pixels,
            modifier,
        }),
        _ => None,
    };
    tracing::debug!(?format, "pictures of what's shared");
    lock(&told.state).format = format;
    if format.is_none() {
        return;
    }
    let places = match modifier {
        Some(_) => 1 << SPA_DATA_DmaBuf,
        None => 1 << SPA_DATA_MemFd | 1 << SPA_DATA_MemPtr,
    };
    let buffers = [
        (
            SPA_PARAM_BUFFERS_buffers,
            0,
            Pod::Range(Box::new(BUFFERS.map(Pod::Int))),
        ),
        (SPA_PARAM_BUFFERS_dataType, 0, Pod::Flags(places)),
    ];
    let meta = |kind, size: Pod| {
        let about = [
            (SPA_PARAM_META_type, 0, Pod::Id(kind)),
            (SPA_PARAM_META_size, 0, size),
        ];
        Object::new(SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta, &about)
    };
    let size = |size: usize| Pod::Int(size as i32);
    // (Only from desktops that don't draw it into the picture.)
    let pointers = POINTERS.map(|side| {
        let pixels = side as usize * side as usize * 4;
        size(size_of::<spa_meta_cursor>() + size_of::<spa_meta_bitmap>() + pixels)
    });
    told.tell(&[
        Object::new(SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers, &buffers),
        meta(SPA_META_Header, size(size_of::<spa_meta_header>())),
        meta(SPA_META_VideoCrop, size(size_of::<spa_meta_region>())),
        meta(SPA_META_Cursor, Pod::Range(Box::new(pointers))),
    ]);
}

unsafe extern "C" fn add_buffer(data: *mut c_void, buffer: *mut pw_buffer) {
    // SAFETY: PipeWire calls this.
    let mut state = lock(unsafe { &told(data).state });
    if let Some(raw) = NonNull::new(buffer) {
        state.count += 1;
        let number = state.count;
        state.buffers.push(Buffer { raw, number });
    }
}

unsafe extern "C" fn remove_buffer(data: *mut c_void, buffer: *mut pw_buffer) {
    // SAFETY: PipeWire calls this.
    let mut state = lock(unsafe { &told(data).state });
    state.buffers.retain(|it| it.raw.as_ptr() != buffer);
    state.newest.take_if(|it| it.raw.as_ptr() == buffer);
}

/// Pictures came.
unsafe extern "C" fn process(data: *mut c_void) {
    // SAFETY: PipeWire calls this.
    let told = unsafe { told(data) };
    let mut any = false;
    // SAFETY: the stream is there, and this is its thread.
    while let Some(raw) =
        NonNull::new(unsafe { (told.library).pw_stream_dequeue_buffer(told.stream) })
    {
        // SAFETY: as above.
        any |= unsafe { told.follow_pointer(raw) };
        let state = lock(&told.state);
        let buffer = state.buffers.iter().find(|it| it.raw == raw).copied();
        let format = state.format;
        drop(state);
        let Some((buffer, format)) = buffer.zip(format) else {
            // SAFETY: as above.
            unsafe { (told.library).pw_stream_queue_buffer(told.stream, raw.as_ptr()) };
            continue;
        };
        // SAFETY: as above.
        let is_good = unsafe { told.picture(buffer, format) }.is_some();
        let old = match is_good {
            true => lock(&told.state).newest.replace(buffer),
            false => Some(buffer),
        };
        any |= is_good;
        if let Some(old) = old {
            told.give_back(old);
        }
    }
    if any {
        told.waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a desktop writes of a pointer, whose drawing is 2x2 pixels in rows of 12 bytes.
    fn told(id: u32, at: i32, drawing: Option<(u32, u32)>) -> Vec<u8> {
        let words = [
            id,
            0,
            at as u32,
            7,
            1,
            2,
            if drawing.is_some() { 28 } else { 0 },
        ];
        let mut told: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
        if let Some((format, side)) = drawing {
            let about = [format, side, side, 12, 20];
            told.extend(about.iter().flat_map(|word| word.to_ne_bytes()));
            for row in 0..side as u8 {
                told.extend([10, 20, 30, 40, 50, 60, 70, 80].map(|it| it + row));
                told.extend([0xff; 4]);
            }
        }
        told
    }

    #[test]
    fn the_pointer_is_as_the_desktop_says() {
        let blue_first = Some((SPA_VIDEO_FORMAT_BGRA, 2));
        let first = pointed(&told(1, -3, blue_first), None).unwrap();
        assert!(first.shows);
        assert_eq!((first.at, first.inside), ((-3, 7), (1, 2)));
        let drawing = first.drawing.clone().unwrap();
        assert_eq!(drawing.size, (2, 2));
        assert_eq!(drawing.pixels[..8], [30, 20, 10, 40, 70, 60, 50, 80]);
        assert_eq!(drawing.pixels[8..12], [31, 21, 11, 41]);
        // It moves, and looks as before.
        let second = pointed(&told(1, 5, None), Some(&first)).unwrap();
        assert_eq!((second.at.0, &second.drawing), (5, &first.drawing));
        // Gone, or without looks, is hidden.
        assert!(!pointed(&told(0, 0, None), Some(&second)).unwrap().shows);
        let empty = Some((SPA_VIDEO_FORMAT_RGBA, 0));
        assert!(!pointed(&told(1, 5, empty), Some(&second)).unwrap().shows);
        // What's cut short is nothing.
        let mut short = told(1, 5, blue_first);
        short.truncate(60);
        assert!(!pointed(&short, None).unwrap().shows);
        assert_eq!(pointed(&short[..20], None), None);
    }
}
