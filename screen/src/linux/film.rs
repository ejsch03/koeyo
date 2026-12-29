//! Plays a video that someone sent, by GStreamer, which about every desktop has. It hands over
//! pictures as large as they're to be, for the window to show like any other, and plays the sound
//! by itself, on the system's speakers.

use super::egl::functions;
use crate::kinds::sources::Thumbnail;
pub use crate::kinds::{film::State, surface::Area};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use libloading::Library;
use rustix::fs::{MemfdFlags, memfd_create};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::File,
    io::{Seek, Write},
    mem,
    os::fd::AsRawFd,
    ptr,
    sync::OnceLock,
    time::Duration,
};

type Handle = *mut c_void;

/// `GstState`
const STOPPED: c_int = 1;
const PAUSED: c_int = 3;
const PLAYING: c_int = 4;

/// `GST_FORMAT_TIME`: in nanoseconds.
const TIME: c_int = 3;

/// `GST_SEEK_FLAG_FLUSH` and `GST_SEEK_FLAG_ACCURATE`: at once, and exactly there.
const EXACTLY: c_int = 1 | 2;

/// `GstMessageType`
const OVER: c_int = 1;
const FAILED: c_int = 2;

/// Where a `GstMessage` says which of those it is: after its `GstMiniObject`.
const KIND_AT: usize = 64;

/// `GST_MAP_READ`
const READ: c_int = 1;

/// What becomes of pictures: the right way up, with square pixels, as large as `fit` says. The
/// last one stays at the end, for whoever asks.
const WAY: &str = "videoconvert ! videoflip video-direction=auto ! videoconvert ! \
                   videoscale name=whole ! capsfilter name=fit ! fakesink name=last sync=true";

/// The same without `videoflip`, which some don't have.
const PLAIN_WAY: &str = "videoconvert ! videoscale name=whole ! capsfilter name=fit ! \
                         fakesink name=last sync=true";

/// What pictures are to be like.
const PIXELS: &str = "video/x-raw,format=RGBA,pixel-aspect-ratio=1/1";

functions! {
    /// GStreamer's functions, and those of what it's made with.
    Functions:
    gst_init_check: fn(*mut c_int, *mut Handle, *mut *mut Error) -> c_int,
    gst_element_factory_make: fn(*const c_char, *const c_char) -> Handle,
    gst_parse_bin_from_description: fn(*const c_char, c_int, *mut *mut Error) -> Handle,
    gst_bin_get_by_name: fn(Handle, *const c_char) -> Handle,
    gst_util_set_object_arg: fn(Handle, *const c_char, *const c_char),
    gst_element_set_state: fn(Handle, c_int) -> c_int,
    gst_element_query_position: fn(Handle, c_int, *mut i64) -> c_int,
    gst_element_query_duration: fn(Handle, c_int, *mut i64) -> c_int,
    gst_element_seek_simple: fn(Handle, c_int, c_int, i64) -> c_int,
    gst_element_get_bus: fn(Handle) -> Handle,
    gst_bus_pop_filtered: fn(Handle, c_int) -> Handle,
    gst_message_parse_error: fn(Handle, *mut *mut Error, *mut *mut c_char),
    gst_mini_object_unref: fn(Handle),
    gst_object_unref: fn(Handle),
    gst_sample_get_buffer: fn(Handle) -> Handle,
    gst_sample_get_caps: fn(Handle) -> Handle,
    gst_caps_get_structure: fn(Handle, u32) -> Handle,
    gst_structure_get_int: fn(Handle, *const c_char, *mut c_int) -> c_int,
    gst_structure_get_fraction: fn(Handle, *const c_char, *mut c_int, *mut c_int) -> c_int,
    gst_element_get_static_pad: fn(Handle, *const c_char) -> Handle,
    gst_pad_get_current_caps: fn(Handle) -> Handle,
    gst_buffer_map: fn(Handle, *mut Mapped, c_int) -> c_int,
    gst_buffer_unmap: fn(Handle, *mut Mapped),
    g_error_free: fn(*mut Error),
    g_free: fn(*mut c_char),
}

/// `g_object_set` and `g_object_get`, which take as many as they're given.
type Properties = unsafe extern "C" fn(Handle, *const c_char, ...);

struct Gst {
    functions: Functions,
    set: Properties,
    get: Properties,
    _libraries: [Library; 2],
}

/// `GError`
#[repr(C)]
pub struct Error {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

/// `GstMapInfo`
#[repr(C)]
pub struct Mapped {
    memory: Handle,
    flags: c_int,
    data: *const u8,
    size: usize,
    most: usize,
    others: [Handle; 8],
}

/// Loads GStreamer, once.
fn gst() -> Result<&'static Gst> {
    static LOADED: OnceLock<Result<Gst, String>> = OnceLock::new();
    let loaded = LOADED.get_or_init(|| load().map_err(|e| format!("{e:#}")));
    loaded.as_ref().map_err(|e| anyhow!("{e}"))
}

fn load() -> Result<Gst> {
    // SAFETY: these libraries do nothing by being loaded, and their functions are as declared here.
    unsafe {
        let open = |name: &str| Library::new(name).context("GStreamer isn't installed");
        let libraries = [open("libgstreamer-1.0.so.0")?, open("libgobject-2.0.so.0")?];
        let find = |name: &CStr| {
            let mut found = libraries.iter().map(|library| {
                let found = library.get::<Handle>(name.to_bytes_with_nul());
                found.ok().map(|found| *found)
            });
            found.find_map(|found| found)
        };
        let functions = Functions::load(find)?;
        let set = *libraries[1].get::<Properties>(b"g_object_set\0")?;
        let get = *libraries[1].get::<Properties>(b"g_object_get\0")?;
        let mut error = ptr::null_mut();
        let started = (functions.gst_init_check)(ptr::null_mut(), ptr::null_mut(), &mut error);
        ensure!(started != 0, "GStreamer doesn't start");
        Ok(Gst {
            functions,
            set,
            get,
            _libraries: libraries,
        })
    }
}

/// What's played.
pub struct Film {
    gst: &'static Gst,
    /// What plays it, where pictures come by as they are, what says how large they're to be, what
    /// has the last one, and what's heard of it all.
    player: Handle,
    between: Handle,
    fit: Handle,
    last: Handle,
    bus: Handle,
    /// The picture that was handed over last.
    shown: Cell<Handle>,
    /// See [`Film::size`].
    size: Cell<Option<(u32, u32)>>,
    asked: Cell<Option<(i32, i32)>>,
    plays: Cell<bool>,
    is_over: Cell<bool>,
    failed: RefCell<Option<String>>,
    _file: File,
}

impl Film {
    /// Plays a file. Its pictures come from [`Film::picture`].
    pub fn start(content: &[u8]) -> Result<Self> {
        let gst = gst()?;
        let f = &gst.functions;
        let file = memfd_create("koeyo video", MemfdFlags::CLOEXEC)?;
        let mut file = File::from(file);
        file.write_all(content)?;
        file.rewind()?;
        // SAFETY: all of these are used as GStreamer has it. Whoever's made here is let go of when
        // the film is dropped; the way that pictures go is the player's.
        unsafe {
            let bin = |way: &str| {
                let way = CString::new(way).ok()?;
                let mut error = ptr::null_mut();
                let bin = (f.gst_parse_bin_from_description)(way.as_ptr(), 1, &mut error);
                if !error.is_null() {
                    (f.g_error_free)(error);
                }
                (!bin.is_null()).then_some(bin)
            };
            let way = bin(WAY).or_else(|| bin(PLAIN_WAY));
            let way = way.context("some of GStreamer's plugins are missing")?;
            let player = (f.gst_element_factory_make)(c"playbin".as_ptr(), ptr::null());
            if player.is_null() {
                (f.gst_object_unref)(way);
                bail!("some of GStreamer's plugins are missing");
            }
            let none = ptr::null::<c_char>();
            let whole = (f.gst_bin_get_by_name)(way, c"whole".as_ptr());
            let between = (f.gst_element_get_static_pad)(whole, c"sink".as_ptr());
            (f.gst_object_unref)(whole);
            (gst.set)(player, c"video-sink".as_ptr(), way, none);
            let film = Self {
                gst,
                player,
                between,
                fit: (f.gst_bin_get_by_name)(way, c"fit".as_ptr()),
                last: (f.gst_bin_get_by_name)(way, c"last".as_ptr()),
                bus: (f.gst_element_get_bus)(player),
                shown: Cell::new(ptr::null_mut()),
                size: Cell::new(None),
                asked: Cell::new(None),
                plays: Cell::new(true),
                is_over: Cell::new(false),
                failed: RefCell::default(),
                _file: file,
            };
            film.tell(film.fit, c"caps", PIXELS);
            film.tell(player, c"uri", &format!("fd://{}", film._file.as_raw_fd()));
            film.go(PLAYING);
            Ok(film)
        }
    }

    /// Changes what something is like.
    fn tell(&self, whom: Handle, what: &CStr, how: &str) {
        let how = CString::new(how).expect("there's no zero in it");
        // SAFETY: it's one of the film's own.
        unsafe { (self.gst.functions.gst_util_set_object_arg)(whom, what.as_ptr(), how.as_ptr()) };
    }

    fn go(&self, state: c_int) {
        // SAFETY: the player is there for as long as the film.
        unsafe { (self.gst.functions.gst_element_set_state)(self.player, state) };
    }

    /// Pictures are to be as large as that from now on.
    pub fn place(&self, area: Area) {
        let size = (area.width.max(16), area.height.max(16));
        if self.size().is_some() && self.asked.replace(Some(size)) != Some(size) {
            let how = format!("{PIXELS},width={},height={}", size.0, size.1);
            self.tell(self.fit, c"caps", &how);
        }
    }

    pub fn play(&self) {
        if self.is_over.replace(false) {
            self.seek(Duration::ZERO);
        }
        self.plays.set(true);
        self.go(PLAYING);
    }

    pub fn pause(&self) {
        self.plays.set(false);
        self.go(PAUSED);
    }

    pub fn seek(&self, to: Duration) {
        if self.is_over.replace(false) {
            self.go(if self.plays.get() { PLAYING } else { PAUSED });
        }
        let to = i64::try_from(to.as_nanos()).unwrap_or(i64::MAX);
        let f = &self.gst.functions;
        // SAFETY: the player is there for as long as the film.
        unsafe { (f.gst_element_seek_simple)(self.player, TIME, EXACTLY, to) };
    }

    /// From 0 to 1.
    pub fn set_volume(&self, volume: f32) {
        self.tell(self.player, c"volume", &format!("{volume:.3}"));
    }

    /// Hears what became of it since.
    fn listen(&self) {
        let f = &self.gst.functions;
        // SAFETY: messages are the film's once they're taken, and errors, once they're read.
        unsafe {
            loop {
                let message = (f.gst_bus_pop_filtered)(self.bus, OVER | FAILED);
                if message.is_null() {
                    break;
                }
                let kind = message.cast::<u8>().add(KIND_AT).cast::<c_int>().read();
                if kind == FAILED {
                    let (mut error, mut more) = (ptr::null_mut(), ptr::null_mut());
                    (f.gst_message_parse_error)(message, &mut error, &mut more);
                    if !error.is_null() {
                        let why = CStr::from_ptr((*error).message).to_string_lossy();
                        let why = why.trim_end_matches('.').to_owned();
                        self.failed.borrow_mut().get_or_insert(why);
                        (f.g_error_free)(error);
                    }
                    (f.g_free)(more);
                } else {
                    self.is_over.set(true);
                }
                (f.gst_mini_object_unref)(message);
            }
        }
    }

    /// How it goes, or why it doesn't.
    pub fn state(&self) -> Result<State> {
        self.listen();
        if let Some(why) = &*self.failed.borrow() {
            bail!("{why}");
        }
        type Ask = unsafe extern "C" fn(Handle, c_int, *mut i64) -> c_int;
        let ask = |what: Ask| {
            let mut time = 0;
            // SAFETY: the player is there for as long as the film.
            let is_known = unsafe { what(self.player, TIME, &mut time) } != 0;
            u64::try_from(time)
                .ok()
                .filter(|_| is_known)
                .map(Duration::from_nanos)
        };
        let f = &self.gst.functions;
        Ok(State {
            size: self.size(),
            length: ask(f.gst_element_query_duration),
            at: ask(f.gst_element_query_position).unwrap_or_default(),
            plays: self.plays.get() && !self.is_over.get(),
        })
    }

    /// The picture that's to show now, if it's another than the last time.
    pub fn picture(&self) -> Option<Thumbnail> {
        let f = &self.gst.functions;
        // SAFETY: the sample is the film's once it's asked for, and what's in it stays for as long
        // as that. It isn't let go of until there's another, which therefore can't be in its place.
        unsafe {
            let mut sample: Handle = ptr::null_mut();
            let none = ptr::null::<c_char>();
            (self.gst.get)(self.last, c"last-sample".as_ptr(), &mut sample, none);
            if sample.is_null() {
                return None;
            }
            let buffer = (f.gst_sample_get_buffer)(sample);
            let before = self.shown.get();
            // (Samples are made for whoever asks. It's what's in them that stays the same.)
            if buffer.is_null() || !before.is_null() && buffer == (f.gst_sample_get_buffer)(before)
            {
                (f.gst_mini_object_unref)(sample);
                return None;
            }
            self.shown.set(sample);
            if !before.is_null() {
                (f.gst_mini_object_unref)(before);
            }
            let about = (f.gst_sample_get_caps)(sample);
            if about.is_null() {
                return None;
            }
            let about = (f.gst_caps_get_structure)(about, 0);
            let size = (
                self.length(about, c"width")?,
                self.length(about, c"height")?,
            );
            let mut mapped = mem::zeroed::<Mapped>();
            if (f.gst_buffer_map)(buffer, &mut mapped, READ) == 0 {
                return None;
            }
            let bytes = std::slice::from_raw_parts(mapped.data, mapped.size);
            let pixels = bytes.get(..size.0 as usize * size.1 as usize * 4);
            let pixels = pixels.map(<[u8]>::to_vec);
            (f.gst_buffer_unmap)(buffer, &mut mapped);
            Some(Thumbnail {
                pixels: pixels?,
                size,
            })
        }
    }

    /// How large pictures are in the file, the right way up, as far as that's known.
    fn size(&self) -> Option<(u32, u32)> {
        let now = self.size_now();
        let size = match (self.size.get(), now) {
            // (Once they're to be of some size, they come like that already. But it's only told
            // after the first that they have to be turned.)
            (Some((width, height)), Some(now)) if self.asked.get().is_some() => {
                match (width > height) == (now.0 > now.1) {
                    true => Some((width, height)),
                    false => Some((height, width)),
                }
            }
            (before, now) => now.or(before),
        };
        self.size.set(size);
        size
    }

    /// How large pictures are where they come by.
    fn size_now(&self) -> Option<(u32, u32)> {
        let f = &self.gst.functions;
        // SAFETY: what's between them comes and goes with the film, and what's known of it now
        // stays until it's let go of here.
        unsafe {
            let about = (f.gst_pad_get_current_caps)(self.between);
            if about.is_null() {
                return None;
            }
            let all = (f.gst_caps_get_structure)(about, 0);
            let size = self.length(all, c"width").zip(self.length(all, c"height"));
            // (Pixels aren't always square.)
            let (mut x, mut y) = (1, 1);
            (f.gst_structure_get_fraction)(all, c"pixel-aspect-ratio".as_ptr(), &mut x, &mut y);
            (f.gst_mini_object_unref)(about);
            let (x, y) = (u64::try_from(x).ok()?, u64::try_from(y).ok()?);
            size.map(|(width, height)| ((u64::from(width) * x / y.max(1)) as u32, height))
        }
    }

    /// One of the lengths in what's known of a picture, which has to be there.
    unsafe fn length(&self, about: Handle, name: &CStr) -> Option<u32> {
        let mut length = 0;
        let ask = self.gst.functions.gst_structure_get_int;
        let is_known = unsafe { ask(about, name.as_ptr(), &mut length) } != 0;
        u32::try_from(length).ok().filter(|_| is_known)
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.go(STOPPED);
        let f = &self.gst.functions;
        // SAFETY: nothing uses them anymore.
        unsafe {
            if !self.shown.get().is_null() {
                (f.gst_mini_object_unref)(self.shown.get());
            }
            for one in [self.between, self.fit, self.last, self.bus, self.player] {
                (f.gst_object_unref)(one);
            }
        }
    }
}
