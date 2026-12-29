//! Videos that were sent: they play in the middle of the window, where pictures show large. The
//! system does that, or the browser (see [`koeyo_screen::film`]).

use super::{App, with_app};
use crate::{AppWindow, Viewer, net::Command};
use koeyo_common::{
    proto::{Fetch, FileId},
    time::{Duration, Instant},
};
use koeyo_screen::film::{Area, Film, State};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{cell::RefCell, rc::Rc};
use tracing::debug;

/// How often it's looked at. (On Linux, the window draws its pictures.)
const LOOK: Duration = match cfg!(target_os = "linux") {
    true => Duration::from_millis(8),
    false => Duration::from_millis(100),
};

/// Without a picture for so long, there won't be one.
const NO_PICTURE: Duration = Duration::from_secs(10);

/// How large it is until that's known.
const UNKNOWN: (f32, f32) = (640.0, 360.0);

/// What names of files end with that may be videos.
const KINDS: [&str; 9] = [
    "mp4", "m4v", "mov", "webm", "mkv", "avi", "ogv", "3gp", "mpg",
];

/// What plays, or is to once it's there.
pub struct Playing {
    id: FileId,
    /// What its name ends with.
    kind: String,
    film: Option<Film>,
    /// Where it shows.
    area: Area,
    /// How large its pictures are, once there's one.
    size: Option<(u32, u32)>,
    since: Instant,
    timer: Timer,
}

/// What a file's name ends with, if that's a video's.
fn kind_of(name: &str) -> Option<String> {
    let (_, kind) = name.rsplit_once('.')?;
    let kind = kind.to_ascii_lowercase();
    KINDS.contains(&kind.as_str()).then_some(kind)
}

/// Whether a file is a video, by its name.
pub fn is_one(name: &str) -> bool {
    kind_of(name).is_some()
}

/// What a video's name ends with, from what it holds: never from what it's called.
pub fn extension(content: &[u8]) -> Option<&'static str> {
    let start = content.get(..12)?;
    match (&start[..4], &start[4..8], &start[8..12]) {
        (_, b"ftyp", b"qt  ") => Some("mov"),
        // (Pictures and music come like that, too.)
        (_, b"ftyp", b"heic" | b"heix" | b"mif1" | b"avif" | b"M4A " | b"M4B ") => None,
        (_, b"ftyp", _) => Some("mp4"),
        (_, b"moov" | b"wide", _) => Some("mov"),
        ([0x1a, 0x45, 0xdf, 0xa3], ..) => {
            let head = &content[..content.len().min(64)];
            match head.windows(4).any(|part| part == b"webm") {
                true => Some("webm"),
                false => Some("mkv"),
            }
        }
        (b"RIFF", _, b"AVI ") => Some("avi"),
        _ => None,
    }
}

pub(super) fn wire(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let viewer = window.global::<Viewer>();
    let on = app.clone();
    viewer.on_toggle(move || on.borrow().toggle_film());
    let on = app.clone();
    viewer.on_seek(move |to| on.borrow_mut().seek_film(to));
    let on = app.clone();
    viewer.on_set_level(move |level| on.borrow_mut().set_film_level(level));
    let on = app.clone();
    viewer.on_placed(move |x, y, width, height| {
        on.borrow_mut().place_film([x, y, width, height]);
    });
    // (While it's closed because of something else that the app does, it's told of that later.)
    viewer.on_closed(|| {
        Timer::single_shot(Duration::ZERO, || with_app(App::close_film));
    });
    let on = app.clone();
    viewer.on_toggle_whole(move || on.borrow().toggle_film_whole());
}

impl App {
    /// Gets a video, and plays it as soon as it's there. `false` if it isn't one.
    pub(super) fn show_film(&mut self, id: FileId, name: &str) -> bool {
        let Some(kind) = kind_of(name) else {
            return false;
        };
        let window = self.window();
        let viewer = window.global::<Viewer>();
        viewer.set_file(id.0 as i32);
        viewer.set_name(name.into());
        viewer.set_film(true);
        viewer.set_note("".into());
        viewer.set_busy(true);
        viewer.set_plays(false);
        viewer.set_at(0.0);
        viewer.set_length(0.0);
        viewer.set_frame(slint::Image::default());
        viewer.set_level(self.settings.screen.film_volume);
        viewer.set_width(UNKNOWN.0);
        viewer.set_height(UNKNOWN.1);
        viewer.set_shown(true);
        self.film = Some(Playing {
            id,
            kind,
            film: None,
            area: Area::default(),
            size: None,
            since: Instant::now(),
            timer: Timer::default(),
        });
        self.command(Command::Fetch(Fetch::File(id)));
        true
    }

    /// A file came, or didn't: it's played if it was asked for that.
    pub(super) fn film_came(&mut self, id: FileId, content: Option<&[u8]>) {
        let speakers = self.settings.audio.speakers.clone();
        let window = self.window();
        let Some(playing) = self.film.as_mut().filter(|it| it.id == id) else {
            return;
        };
        if playing.film.is_some() {
            return; // it was asked for again, to be saved
        }
        window.global::<Viewer>().set_busy(false);
        let Some(content) = content else {
            return self.film_failed("That file is gone.");
        };
        let kind = extension(content).unwrap_or(&playing.kind);
        match start(&window, content, kind, speakers.as_deref()) {
            Ok(film) => {
                film.set_volume(self.settings.screen.film_volume);
                playing.film = Some(film);
                playing.since = Instant::now();
                let look = || with_app(App::follow_film);
                playing.timer.start(TimerMode::Repeated, LOOK, look);
            }
            Err(e) => self.film_failed(&format!("This can't be played here: {e:#}.")),
        }
    }

    fn film_failed(&mut self, why: &str) {
        let window = self.window();
        let viewer = window.global::<Viewer>();
        viewer.set_note(why.into());
        viewer.set_plays(false);
        if let Some(playing) = &mut self.film {
            playing.film = None;
            playing.timer.stop();
        }
    }

    /// Shows how it goes.
    fn follow_film(&mut self) {
        let window = self.window();
        let Some(playing) = &mut self.film else {
            return;
        };
        let Some(film) = &playing.film else { return };
        #[cfg(target_os = "linux")]
        if let Some(picture) = film.picture() {
            use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
            let (width, height) = picture.size;
            let buffer =
                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&picture.pixels, width, height);
            (window.global::<Viewer>()).set_frame(Image::from_rgba8(buffer));
        }
        let state = match film.state() {
            Ok(state) => state,
            Err(e) => {
                debug!("a video doesn't play: {e:#}");
                return self.film_failed(&format!("This can't be played here: {e:#}."));
            }
        };
        let State {
            size,
            length,
            at,
            plays,
        } = state;
        let viewer = window.global::<Viewer>();
        viewer.set_plays(plays);
        viewer.set_at(at.as_secs_f32());
        viewer.set_length(length.unwrap_or_default().as_secs_f32());
        let Some(size) = size else {
            if playing.since.elapsed() > NO_PICTURE {
                self.film_failed("This can't be played here: it doesn't start.");
            }
            return;
        };
        // (It may change: some are turned the right way up only once they play.)
        if playing.size.replace(size) == Some(size) {
            return;
        }
        let (width, height) = size;
        if width == 0 || height == 0 {
            // (Only the sound plays, then.)
            return viewer.set_note("There are no pictures in this that can be shown here.".into());
        }
        let scale = window.window().scale_factor();
        viewer.set_width(width as f32 / scale);
        viewer.set_height(height as f32 / scale);
        film.place(playing.area);
    }

    /// The window has its place there now.
    fn place_film(&mut self, [x, y, width, height]: [f32; 4]) {
        let scale = self.window().window().scale_factor();
        let pixels = |length: f32| (length * scale).round() as i32;
        let Some(playing) = &mut self.film else {
            return;
        };
        playing.area = Area {
            x: pixels(x),
            y: pixels(y),
            width: pixels(x + width) - pixels(x),
            height: pixels(y + height) - pixels(y),
        };
        if let Some(film) = playing.film.as_ref().filter(|_| playing.size.is_some()) {
            film.place(playing.area);
        }
    }

    fn toggle_film(&self) {
        let window = self.window();
        let viewer = window.global::<Viewer>();
        let Some(film) = self.film.as_ref().and_then(|it| it.film.as_ref()) else {
            return;
        };
        let plays = !viewer.get_plays();
        match plays {
            true => film.play(),
            false => film.pause(),
        }
        viewer.set_plays(plays);
    }

    /// Goes on from so many seconds.
    fn seek_film(&mut self, to: f32) {
        let window = self.window();
        let viewer = window.global::<Viewer>();
        let to = to.clamp(0.0, viewer.get_length().max(0.0));
        if let Some(film) = self.film.as_ref().and_then(|it| it.film.as_ref()) {
            film.seek(Duration::from_secs_f32(to));
            viewer.set_at(to);
        }
    }

    fn set_film_level(&mut self, level: f32) {
        let level = level.clamp(0.0, 1.0);
        self.settings.screen.film_volume = level;
        self.window().global::<Viewer>().set_level(level);
        if let Some(film) = self.film.as_ref().and_then(|it| it.film.as_ref()) {
            film.set_volume(level);
        }
    }

    /// It takes the whole screen, or gives it back.
    pub(super) fn toggle_film_whole(&self) {
        let window = self.window();
        let viewer = window.global::<Viewer>();
        let whole = !viewer.get_whole();
        viewer.set_whole(whole);
        // (What's watched may have it already.)
        window.window().set_fullscreen(whole || window.get_full());
    }

    fn close_film(&mut self) {
        let window = self.window();
        let viewer = window.global::<Viewer>();
        if viewer.get_shown() {
            return; // there's another already
        }
        if self.film.take().is_none() {
            return;
        }
        if viewer.get_whole() {
            self.toggle_film_whole();
        }
        viewer.set_frame(slint::Image::default());
        self.save();
    }
}

#[cfg(windows)]
fn start(
    window: &AppWindow,
    content: &[u8],
    kind: &str,
    speakers: Option<&str>,
) -> anyhow::Result<Film> {
    // (That's how it's called where sound is played otherwise: `wasapi:` and Windows' own id.)
    let speakers = speakers.map(|id| id.split_once(':').map_or(id, |(_, id)| id));
    Film::start(crate::stage::handle(window)?, content, kind, speakers)
}

#[cfg(target_os = "linux")]
fn start(_: &AppWindow, content: &[u8], _: &str, _: Option<&str>) -> anyhow::Result<Film> {
    Film::start(content)
}

#[cfg(target_arch = "wasm32")]
fn start(
    _: &AppWindow,
    content: &[u8],
    kind: &str,
    speakers: Option<&str>,
) -> anyhow::Result<Film> {
    Film::start(&crate::web::page::part("videos"), content, kind, speakers)
}

#[cfg(not(any(windows, target_os = "linux", target_arch = "wasm32")))]
fn start(_: &AppWindow, _: &[u8], _: &str, _: Option<&str>) -> anyhow::Result<Film> {
    Film::start()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_are_known_by_their_names() {
        assert!(is_one("clip.mp4"));
        assert!(is_one("Some Clip.MOV"));
        assert!(!is_one("mp4"));
        assert!(!is_one("clip.mp4.exe"));
        assert!(!is_one("notes.txt"));
    }

    #[test]
    fn what_a_video_is_comes_from_what_it_holds() {
        let started = |start: &[u8]| {
            let mut content = start.to_vec();
            content.resize(80, 0);
            extension(&content)
        };
        assert_eq!(started(b"\0\0\0\x20ftypisom"), Some("mp4"));
        assert_eq!(started(b"\0\0\0\x14ftypqt  "), Some("mov"));
        assert_eq!(started(b"\0\0\0\x1cftypavif"), None);
        assert_eq!(
            started(b"\x1aE\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm"),
            Some("webm")
        );
        assert_eq!(
            started(b"\x1aE\xdf\xa3\xa3\x42\x86\x81\x01\x42\x82\x88matroska"),
            Some("mkv")
        );
        assert_eq!(started(b"RIFF\0\0\0\0AVI LIST"), Some("avi"));
        assert_eq!(started(b"MZ\x90\0\x03\0\0\0\x04\0\0\0"), None);
        assert_eq!(extension(b"short"), None);
    }
}
