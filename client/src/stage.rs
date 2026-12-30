//! What the user shares, and what they watch, as it shows in the window. (What goes over the
//! network for it is up to [`crate::screens`].)

use crate::{
    AppWindow, Lending, Prefs, SourceRow, ViewerRow, backdrop, net::Command, rooms::Rooms,
    screens::Wanted, settings::ScreenSettings, zoom::screen_scale,
};
use anyhow::Result;
use koeyo_common::{
    proto::*,
    time::{Duration, Instant},
};
#[cfg(target_arch = "wasm32")]
use koeyo_screen::capture::{self, Chosen, Handed};
#[cfg(target_os = "linux")]
use koeyo_screen::surface::Parent;
use koeyo_screen::{
    capture::Target,
    share,
    sources::{self, Source, Thumbnail},
    surface::{Area, Surface},
    watch,
};
use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, VecModel, Weak,
    platform::{Key, WindowEvent},
};
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::thread;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
#[cfg(windows)]
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

/// What there is to choose from, as the window shows it.
const SHARED_FPS: [u32; 3] = [30, 60, 120];
const SHARED_MBPS: [u32; 4] = [5, 10, 20, 40];
const WATCHED_LINES: [u16; 4] = [0, 1080, 720, 480];
const WATCHED_FPS: [u16; 7] = [0, 240, 144, 120, 60, 30, 15];
const WATCHED_MBPS: [u32; 4] = [0, 20, 10, 5];

/// The one of [`WATCHED_FPS`] that watching begins with: 60, which is all that most screens show.
const USUAL_FPS: usize = 4;

/// While nobody can see the picture, there's the least of it: just enough for it to be there at
/// once, and sharp soon after, when someone can again.
const LEAST: Quality = Quality {
    lines: 360,
    fps: 10,
    kbps: 1_000,
};

/// It has to be out of sight for so long for that. (Changing between windows is no reason.)
const UNSEEN: Duration = Duration::from_secs(5);

/// The size of the small pictures of what there is to share: enough for sharp screens.
#[cfg(not(target_arch = "wasm32"))]
const THUMBNAIL: (u32, u32) = (480, 270);

/// Joining the channel of someone whom the user wants to watch doesn't take longer than this.
const JOINED: Duration = Duration::from_secs(5);

/// The user is told when they're told this often in a row that no pictures come: after a second
/// and a half.
const SILENT: u32 = 3;

/// Windows' name for the window.
#[cfg(windows)]
pub fn handle(window: &AppWindow) -> Result<HWND> {
    use anyhow::{Context, bail};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window().window_handle();
    let handle = handle.window_handle().context("there's no window")?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        bail!("this isn't one of Windows' windows");
    };
    Ok(HWND(handle.hwnd.get() as _))
}

/// The window, as Wayland or X11 knows it.
#[cfg(target_os = "linux")]
pub fn parent(window: &AppWindow) -> Result<Parent> {
    use anyhow::{Context, bail};
    use raw_window_handle::{
        HasDisplayHandle, HasWindowHandle, RawDisplayHandle as Display, RawWindowHandle as Window,
    };
    let slint = window.window().window_handle();
    let handle = slint.window_handle().context("there's no window")?;
    let display = slint.display_handle().context("there's no window")?;
    match (display.as_raw(), handle.as_raw()) {
        (Display::Wayland(display), Window::Wayland(window)) => {
            Ok(Parent::Wayland(display.display, window.surface))
        }
        (Display::Xlib(display), Window::Xlib(window)) => {
            let display = display.display.context("there's no way to the desktop")?;
            // (X11 has no larger numbers. Xlib does.)
            Ok(Parent::X11(display, window.window as u32))
        }
        _ => bail!("nobody knows this kind of window"),
    }
}

/// Whether koeyo is the app that's used now. (Any of its windows: what's watched has one of its
/// own.)
#[cfg(windows)]
pub fn is_used(_window: &AppWindow) -> bool {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
    process == std::process::id()
}

/// Whether the page is what's used now.
#[cfg(target_arch = "wasm32")]
pub fn is_used(_window: &AppWindow) -> bool {
    let document = crate::web::page::document();
    !document.hidden() && document.has_focus().unwrap_or(false)
}

/// Whether koeyo is the app that's used now: whether its window has the keyboard.
#[cfg(not(any(windows, target_arch = "wasm32")))]
pub fn is_used(window: &AppWindow) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    let focused = window
        .window()
        .with_winit_window(|window| window.has_focus());
    focused.unwrap_or(false)
}

pub struct Stage {
    window: Weak<AppWindow>,
    commands: UnboundedSender<Command>,
    pub settings: ScreenSettings,
    /// Whom the user wants to watch, once they're in the same channel.
    wanted: Option<(SessionId, Instant)>,
    watched: Option<Watched>,
    /// What pictures show in, once there was one.
    surface: Option<Surface>,
    shared: Option<Shared>,
    /// What there is to share, as the window shows it.
    sources: Vec<Source>,
    source_rows: Rc<VecModel<SourceRow>>,
    /// How many times that was looked for.
    looks: u32,
    /// The desktop asks the user what to share, or the browser does.
    #[cfg(any(target_os = "linux", target_arch = "wasm32"))]
    asks: bool,
}

/// What the user watches.
struct Watched {
    sharer: SessionId,
    wishes: Wishes,
    /// Once there's a picture.
    size: Option<(u32, u32)>,
    /// How many times in a row there were none.
    silent: u32,
    /// Since when nobody can see it, and whether there's only the [`LEAST`] of it for that.
    unseen: Option<Instant>,
    is_least: bool,
    /// The sharer lets the user control it.
    lent: bool,
    /// How it looked when it was asked last (see [`Stage::ask_look`]).
    look: Option<Thumbnail>,
}

/// What the user shares.
struct Shared {
    what: Wanted,
    /// The server knows of it.
    is_known: bool,
    /// Who watches, and their names.
    viewers: Vec<(SessionId, String)>,
    /// Whom of them the user lets control it, and whether they do just now.
    lent: Option<(SessionId, bool)>,
    stats: share::Stats,
}

/// What's found when looking for what there is to share.
pub enum Found {
    Sources(Vec<Source>),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Thumbnail(Target, Thumbnail),
}

impl Stage {
    pub fn new(
        window: Weak<AppWindow>,
        commands: UnboundedSender<Command>,
        settings: ScreenSettings,
    ) -> Self {
        let source_rows = Rc::new(VecModel::default());
        let stage = Self {
            window,
            commands,
            settings,
            wanted: None,
            watched: None,
            surface: None,
            shared: None,
            sources: Vec::new(),
            source_rows: source_rows.clone(),
            looks: 0,
            #[cfg(any(target_os = "linux", target_arch = "wasm32"))]
            asks: false,
        };
        stage.window().set_sources(ModelRc::from(source_rows));
        stage.show_settings();
        stage
    }

    fn window(&self) -> AppWindow {
        self.window
            .upgrade()
            .expect("the window lasts as long as its thread")
    }

    fn command(&self, command: Command) {
        // The thread only ends when the app does.
        let _ = self.commands.send(command);
    }

    /// Shows how the user wants to share and to hear.
    fn show_settings(&self) {
        let (window, settings) = (self.window(), &self.settings);
        window.set_share_fps(nearest(&SHARED_FPS, settings.fps));
        window.set_share_bitrate(nearest(&SHARED_MBPS, settings.mbps));
        window.set_share_sound(settings.sound);
        // (Linux' desktops don't say whose window it is that's shared.)
        window.set_own_sound(!cfg!(target_os = "linux"));
        window.set_share_game(settings.game);
        window.set_volume(settings.volume);
        window.set_chat_wide(settings.chat_width);
        window.set_chat_share(settings.chat_share);
    }

    /// The user gave the chat more or less room beside the picture.
    pub fn keep_chat_size(&mut self) {
        let window = self.window();
        self.settings.chat_width = window.get_chat_wide();
        self.settings.chat_share = window.get_chat_share();
    }

    /// The user wants to watch what someone shares. Returns the channel to join for that, if
    /// they aren't there.
    pub fn watch(
        &mut self,
        sharer: SessionId,
        rooms: &mut Rooms,
        deafened: bool,
    ) -> Option<ChannelId> {
        let member = rooms.member(sharer)?;
        if member.sharing.is_none() || sharer == rooms.me() {
            return None;
        }
        let there = member.channel;
        self.wanted = Some((sharer, Instant::now()));
        if rooms.here() != Some(there) {
            return Some(there);
        }
        self.update(rooms, deafened);
        None
    }

    /// Goes by who's where, and who shares something, as it is now.
    pub fn update(&mut self, rooms: &mut Rooms, deafened: bool) {
        let here = rooms.here();
        // What someone shares where the user is.
        let shown = |who| {
            let member = rooms.member(who).filter(|m| Some(m.channel) == here)?;
            Some((member.user.name.clone(), member.sharing.clone()?))
        };
        if let Some(shared) = &mut self.shared {
            let is_known = shown(rooms.me()).is_some();
            if here.is_none() || shared.is_known && !is_known {
                self.stop_sharing(); // the server ended it: the user went elsewhere
            } else {
                shared.is_known |= is_known;
            }
        }
        // (If that takes longer, something else happened meanwhile.)
        self.wanted = self.wanted.filter(|wanted| wanted.1.elapsed() < JOINED);
        let wanted = self.wanted.and_then(|(who, _)| Some((who, shown(who)?)));
        if let Some((who, (name, sharing))) = wanted {
            self.wanted = None;
            self.start(who, &name, &sharing, deafened);
        }
        if let Some(watched) = &self.watched {
            match shown(watched.sharer) {
                Some((_, sharing)) => self.wish(&sharing, deafened),
                None => self.stop_watching(),
            }
        }
        rooms.watches(self.watched.as_ref().map(|watched| watched.sharer));
    }

    /// Starts to watch someone.
    fn start(&mut self, sharer: SessionId, name: &str, sharing: &Sharing, deafened: bool) {
        if (self.watched.as_ref()).is_some_and(|w| w.sharer == sharer) {
            return;
        }
        let window = self.window();
        window.set_stream_quality(0);
        window.set_stream_fps(USUAL_FPS as i32);
        window.set_stream_bitrate(0);
        window.set_stream_stats("".into());
        window.set_stream_trouble(false);
        window.set_sharer(name.into());
        window.set_stream_title(sharing.title.as_str().into());
        window.set_stream_has_sound(sharing.sound);
        window.set_stream_note(format!("Waiting for {name}'s screen…").into());
        window.set_watching(true);
        let wishes = Wishes {
            quality: Quality {
                fps: WATCHED_FPS[USUAL_FPS],
                ..Quality::default()
            },
            sound: self.hears(sharing, deafened),
        };
        self.watched = Some(Watched {
            sharer,
            wishes,
            size: None,
            silent: 0,
            unseen: None,
            is_least: false,
            lent: false,
            look: None,
        });
        if let Some(surface) = &self.surface {
            surface.hide(); // what was shown before
        }
        self.tell_wishes();
        self.command(Command::Volume(self.settings.volume));
    }

    /// Whether the user wants to hear what's shared.
    fn hears(&self, sharing: &Sharing, deafened: bool) -> bool {
        sharing.sound && !deafened && self.settings.volume > 0.0
    }

    /// Goes on with what someone shares now.
    fn wish(&mut self, sharing: &Sharing, deafened: bool) {
        let sound = self.hears(sharing, deafened);
        let window = self.window();
        window.set_stream_title(sharing.title.as_str().into());
        window.set_stream_has_sound(sharing.sound);
        if let Some(watched) = &mut self.watched
            && watched.wishes.sound != sound
        {
            watched.wishes.sound = sound;
            self.tell_wishes();
        }
    }

    /// Goes by whether the picture can be seen: what's sent for nobody takes as much of
    /// everyone's connections and GPUs.
    pub fn mind_who_looks(&mut self) {
        self.follow_window();
        let is_seen = (self.surface.as_ref()).is_none_or(|surface| surface.is_seen());
        let Some(watched) = &mut self.watched else {
            return;
        };
        // (Before there's a picture, nothing shows anyway.)
        let is_least = match is_seen || watched.size.is_none() {
            true => {
                watched.unseen = None;
                false
            }
            false => watched.unseen.get_or_insert_with(Instant::now).elapsed() >= UNSEEN,
        };
        if watched.is_least != is_least {
            watched.is_least = is_least;
            tracing::debug!(is_least, "who watches can see it, or not");
            self.tell_wishes();
        }
    }

    /// Asks for what the user watches, the way they want it.
    fn tell_wishes(&mut self) {
        let Some(watched) = &self.watched else { return };
        let (sharer, mut wishes) = (watched.sharer, watched.wishes);
        if watched.is_least {
            wishes.quality = LEAST;
        }
        match self.surface() {
            Ok(surface) => {
                let canvas = surface.canvas();
                self.command(Command::Watch(sharer, wishes, canvas));
            }
            Err(e) => self.cannot_show(&format!("{e:#}")),
        }
    }

    /// Where pictures show.
    fn surface(&mut self) -> Result<&Surface> {
        if self.surface.is_none() {
            #[cfg(windows)]
            let surface = Surface::new(handle(&self.window())?)?;
            // SAFETY: this is the window's thread, and the connection to the desktop lasts as long
            // as that. (The window goes when it's hidden, on Wayland: see `follow_window`.)
            #[cfg(target_os = "linux")]
            let surface = unsafe { Surface::new(parent(&self.window())?)? };
            #[cfg(target_arch = "wasm32")]
            let surface = Surface::new(&crate::web::page::part("videos"), |canvas, drawn| {
                use crate::{net::start as network, web::workers::Letter};
                network::tell(Letter::new(&network::Order::Canvas(canvas)).with(drawn));
            })?;
            #[cfg(not(any(windows, target_os = "linux", target_arch = "wasm32")))]
            let surface = Surface::new()?;
            self.surface = Some(surface);
        }
        Ok(self.surface.as_ref().expect("it was just made"))
    }

    /// On Wayland, a window that was hidden is another one once it's back. What's watched has to
    /// show in that.
    #[cfg(target_os = "linux")]
    fn follow_window(&mut self) {
        let Ok(parent) = parent(&self.window()) else {
            return; // it's hidden
        };
        if self.surface.as_ref().is_none_or(|it| it.is_in(parent)) {
            return;
        }
        self.surface = None;
        if let Some(watched) = &mut self.watched {
            (watched.size, watched.unseen, watched.is_least) = (None, None, false);
            // (Who draws knows the old one.)
            self.command(Command::StopWatching);
            self.tell_wishes();
        }
    }

    /// It's always the same one.
    #[cfg(not(target_os = "linux"))]
    const fn follow_window(&self) {}

    fn cannot_show(&self, why: &str) {
        if let Some(surface) = &self.surface {
            surface.hide();
        }
        let note = format!("This can't be shown: {why}.");
        self.window().set_stream_note(note.into());
        self.command(Command::StopWatching);
    }

    pub fn stop_watching(&mut self) {
        self.wanted = None;
        if self.watched.take().is_none() {
            return;
        }
        if let Some(surface) = &self.surface {
            surface.hide();
        }
        let window = self.window();
        if window.get_full() {
            self.toggle_full();
        }
        window.set_watching(false);
        self.show_lent(false);
        self.command(Command::StopWatching);
    }

    /// Someone lets the user control what they share, or not anymore. Returns their name, if
    /// that's news.
    pub fn lent(&mut self, sharer: SessionId, lent: bool) -> Option<String> {
        let watched = self.watched.as_mut().filter(|w| w.sharer == sharer)?;
        let was_lent = std::mem::replace(&mut watched.lent, lent);
        self.show_lent(lent);
        (was_lent != lent).then(|| self.window().get_sharer().into())
    }

    fn show_lent(&self, lent: bool) {
        let window = self.window();
        let lending = window.global::<Lending>();
        lending.set_lent(lent);
        lending.set_holds(false);
        #[cfg(target_arch = "wasm32")]
        crate::web::hold::lent(lent);
    }

    /// Hands the user's mouse and keyboard to the sharer, or takes them back.
    pub fn hold(&self, hold: bool) {
        self.command(Command::Hold(hold));
    }

    /// Asks how the picture looks, for what's drawn behind the settings. Returns whether there
    /// is one, which then comes in a moment.
    pub fn ask_look(&mut self) -> bool {
        let Some(watched) = &mut self.watched else {
            return false;
        };
        watched.look = None;
        let any = watched.size.is_some();
        if any {
            self.command(Command::Look);
        }
        any
    }

    /// How the picture looked then, and where it goes now.
    pub fn looked(&self) -> Option<backdrop::Watched> {
        let watched = self.watched.as_ref()?;
        let look = watched.look.clone()?;
        let (seen, picture) = self.areas(watched.size?);
        Some(backdrop::Watched {
            look,
            seen,
            picture,
        })
    }

    /// Where the window has room for a picture of that size: what of it is seen, and all of it.
    fn areas(&self, size: (u32, u32)) -> (Area, Area) {
        let window = self.window();
        let scale = window.window().scale_factor();
        let pixels = |length: f32| (length * scale).round() as i32;
        let (left, top) = (window.get_stream_x(), window.get_stream_y());
        let area = Area {
            x: pixels(left),
            y: pixels(top),
            width: pixels(left + window.get_stream_width()) - pixels(left),
            height: pixels(top + window.get_stream_height()) - pixels(top),
        };
        let picture = area.fit(size);
        let covered = pixels(top + window.get_stream_covered());
        let hidden = (covered - picture.y).clamp(0, picture.height);
        let seen = Area {
            y: picture.y + hidden,
            height: picture.height - hidden,
            ..picture
        };
        (seen, picture)
    }

    /// Puts the picture where there's room for it.
    pub fn place(&self) {
        let size = self.watched.as_ref().and_then(|watched| watched.size);
        let (Some(surface), Some(size)) = (&self.surface, size) else {
            return;
        };
        let window = self.window();
        if window.get_stream_behind() {
            return surface.hide(); // it would cover that
        }
        let (seen, picture) = self.areas(size);
        let moved = surface.place(seen, picture, screen_scale(&window));
        let scale = window.window().scale_factor();
        let pixels = |length: f32| (length * scale).round() as i32;
        let hole = window.get_person_shown().then(|| Area {
            x: pixels(window.get_person_x()),
            y: pixels(window.get_person_y()),
            width: pixels(window.get_person_width()),
            height: pixels(window.get_person_height()),
        });
        let cut = surface.cut_out(seen, hole, pixels(window.get_person_corner()));
        #[cfg(target_arch = "wasm32")]
        crate::web::hold::shows(seen, picture, hole);
        if moved || cut {
            self.command(Command::Repaint);
        }
    }

    pub fn toggle_full(&self) {
        let window = self.window();
        let full = !window.get_full();
        window.set_full(full);
        window.window().set_fullscreen(full);
    }

    pub fn set_volume(&mut self, volume: f32) {
        let was_silent = self.settings.volume == 0.0;
        self.settings.volume = volume;
        self.window().set_volume(volume);
        self.command(Command::Volume(volume));
        if was_silent != (volume == 0.0) && self.watched.is_some() {
            // It's not sent if nobody wants to hear it.
            if let Some(watched) = &mut self.watched {
                watched.wishes.sound = volume > 0.0 && self.window.unwrap().get_stream_has_sound();
            }
            self.tell_wishes();
        }
    }

    /// The user wants it with other choices of those the window shows.
    pub fn set_quality(&mut self, lines: i32, fps: i32, mbps: i32) {
        let window = self.window();
        window.set_stream_quality(lines);
        window.set_stream_fps(fps);
        window.set_stream_bitrate(mbps);
        let Some(watched) = &mut self.watched else {
            return;
        };
        watched.wishes.quality = Quality {
            lines: WATCHED_LINES.get(lines as usize).copied().unwrap_or(0),
            fps: WATCHED_FPS.get(fps as usize).copied().unwrap_or(0),
            kbps: 1000 * WATCHED_MBPS.get(mbps as usize).copied().unwrap_or(0),
        };
        self.tell_wishes();
    }

    /// How it goes with what someone shares.
    pub fn see(&mut self, sharer: SessionId, event: watch::Event) {
        let window = self.window();
        let Some(watched) = self.watched.as_mut().filter(|w| w.sharer == sharer) else {
            return; // from before
        };
        match event {
            watch::Event::Size(size) => {
                watched.size = Some(size);
                window.set_stream_note("".into());
                self.place();
            }
            watch::Event::Goes(stats) => {
                // (There are some even if nothing moves.)
                watched.silent = if stats.fps > 0.0 {
                    0
                } else {
                    watched.silent + 1
                };
                let is_silent = watched.size.is_some() && watched.silent >= SILENT;
                window.set_stream_trouble(is_silent);
                window.set_stream_stats(match is_silent {
                    true => "No signal".into(),
                    false => describe(watched.size, &stats).into(),
                });
                // Should it have moved without a word.
                self.place();
                self.mind_who_looks();
            }
            watch::Event::Failed(why) => {
                watched.size = None;
                self.cannot_show(&why);
            }
            watch::Event::Looks(look) => {
                watched.look = Some(look);
                // The settings waited for it.
                let prefs = window.global::<Prefs>();
                if prefs.get_opening() || prefs.get_shown() {
                    prefs.invoke_draw_soon();
                }
            }
            #[cfg(target_arch = "wasm32")]
            watch::Event::Pointer(look) => crate::web::hold::look(look),
            watch::Event::Holds(holds) => {
                // (It may have ended meanwhile.)
                let holds = holds && watched.lent;
                window.global::<Lending>().set_holds(holds);
                #[cfg(target_arch = "wasm32")]
                crate::web::hold::holds(holds);
                // (It may have been hidden, which only the window itself undoes on Wayland.)
                #[cfg(target_os = "linux")]
                {
                    use slint::winit_030::WinitWindowAccessor;
                    let window = window.window();
                    window.with_winit_window(|window| window.set_cursor_visible(true));
                }
                if holds {
                    // The window may never hear of their release. (Not at once, as this may be
                    // because of one.)
                    Timer::single_shot(Duration::ZERO, move || {
                        for key in [Key::Control, Key::Shift, Key::Alt, Key::Meta] {
                            let text = key.into();
                            window
                                .window()
                                .dispatch_event(WindowEvent::KeyReleased { text });
                        }
                    });
                }
            }
        }
    }

    /// Shows what there is to share, as it's found.
    pub fn look(&mut self) -> (u32, UnboundedReceiver<Found>) {
        self.looks += 1;
        let (found, finds) = mpsc::unbounded_channel();
        // (A browser has one answer, and at once.)
        #[cfg(target_arch = "wasm32")]
        let _ = found.send(Found::Sources(sources::list()));
        #[cfg(not(target_arch = "wasm32"))]
        thread::spawn(move || {
            let sources = sources::list();
            let targets: Vec<_> = sources.iter().map(|source| source.target).collect();
            let _ = found.send(Found::Sources(sources));
            // For as long as someone wants to know.
            sources::thumbnails(&targets, THUMBNAIL, |target, thumbnail| match thumbnail {
                Some(thumbnail) => found.send(Found::Thumbnail(target, thumbnail)).is_ok(),
                None => !found.is_closed(),
            });
        });
        self.sources.clear();
        self.source_rows.set_vec(Vec::new());
        let window = self.window();
        window.set_looking(true);
        window.set_picker_shown(true);
        self.place();
        (self.looks, finds)
    }

    /// Returns whether more is wanted.
    pub fn found(&mut self, look: u32, found: Found) -> bool {
        let window = self.window();
        if look != self.looks || !window.get_picker_shown() {
            return false;
        }
        match found {
            Found::Sources(sources) => {
                let row = |source: &Source| SourceRow {
                    name: source.name.as_str().into(),
                    detail: source.detail.as_str().into(),
                    picture: Image::default(),
                };
                self.source_rows
                    .set_vec(sources.iter().map(row).collect::<Vec<_>>());
                let shared = self.shared.as_ref().map(|shared| shared.what.target);
                let at = sources.iter().position(|s| Some(s.target) == shared);
                window.set_source(at.unwrap_or(0) as i32);
                window.set_looking(false);
                self.sources = sources;
            }
            Found::Thumbnail(target, Thumbnail { pixels, size }) => {
                let at = self.sources.iter().position(|s| s.target == target);
                let Some((i, row)) = at.and_then(|i| Some((i, self.source_rows.row_data(i)?)))
                else {
                    return true;
                };
                let (width, height) = size;
                let pixels =
                    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, width, height);
                let picture = Image::from_rgba8(pixels);
                self.source_rows
                    .set_row_data(i, SourceRow { picture, ..row });
            }
        }
        true
    }

    pub fn close_picker(&self) {
        self.window().set_picker_shown(false);
        self.source_rows.set_vec(Vec::new());
        self.place();
    }

    /// What's chosen in the picker.
    #[cfg(not(target_arch = "wasm32"))]
    fn chosen(&self) -> Option<&Source> {
        let chosen = usize::try_from(self.window().get_source()).ok()?;
        self.sources.get(chosen)
    }

    /// Shares what's chosen.
    #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
    pub fn share(&mut self) {
        let Some(source) = self.chosen() else {
            return;
        };
        // A window's title may say more than others are to know, such as whom a message is to.
        let title = match source.target {
            Target::Window(_) => &source.detail,
            Target::Screen(_) => &source.name,
        };
        self.share_that(source.target, title.clone(), self.settings.sound);
    }

    /// What to have the desktop ask for, if it's to do that now. The answer goes to
    /// [`Stage::answered`].
    #[cfg(target_os = "linux")]
    pub fn ask(&mut self) -> Option<Target> {
        let what = self.chosen().filter(|_| !self.asks)?.target;
        self.set_asks(true);
        Some(what)
    }

    /// Has the browser ask what to share, if it's to do that now. The answer goes to
    /// [`Stage::answered`].
    #[cfg(target_arch = "wasm32")]
    pub fn ask<F: FnOnce(Target) + 'static>(
        &mut self,
        ended: F,
    ) -> Option<impl Future<Output = Result<Option<Chosen>>> + use<F>> {
        if self.asks {
            return None;
        }
        self.set_asks(true);
        let settings = &self.settings;
        let fps = share::rate(settings.fps, settings.game);
        Some(capture::ask(fps, settings.sound, ended))
    }

    /// Shares what the user chose when the browser asked them, if they did. Returns what to tell
    /// them.
    #[cfg(target_arch = "wasm32")]
    pub fn answered(&mut self, answer: Result<Option<Chosen>>) -> Option<String> {
        use crate::{net::start as network, web::workers::Letter};
        self.set_asks(false);
        let chosen = match answer {
            Ok(chosen) => chosen?,
            Err(why) => return Some(format!("Your screen can't be shared: {why:#}.")),
        };
        if !self.window().get_picker_shown() {
            chosen.target.end(); // they closed that meanwhile
            return None;
        }
        let mut letter = Letter::new(&network::Order::Chosen(chosen.target));
        let Handed { pictures, sound } = chosen.handed;
        let has_sound = sound.is_some();
        letter.things.extend(pictures.into_iter().chain(sound));
        network::tell(letter);
        let before = self.shared.as_ref().map(|shared| shared.what.target);
        self.share_that(chosen.target, chosen.title.into(), has_sound);
        if let Some(before) = before {
            before.end();
        }
        chosen.silent.map(Into::into)
    }

    /// The user had the browser end what's shared.
    #[cfg(target_arch = "wasm32")]
    pub fn ended(&mut self, target: Target) {
        if self
            .shared
            .as_ref()
            .is_some_and(|it| it.what.target == target)
        {
            self.stop_sharing();
        }
    }

    #[cfg(any(target_os = "linux", target_arch = "wasm32"))]
    fn set_asks(&mut self, asks: bool) {
        self.asks = asks;
        self.window().set_asking(asks);
    }

    /// Shares what the user chose when the desktop asked them, if they did. Returns what to tell
    /// them, if that didn't work.
    #[cfg(target_os = "linux")]
    pub fn answered(&mut self, answer: Result<Option<Target>>) -> Option<String> {
        self.set_asks(false);
        match answer {
            Ok(Some(target)) if self.window().get_picker_shown() => {
                // (What it's called is only known to the desktop.)
                let title = match target {
                    Target::Screen(_) => "a screen",
                    Target::Window(_) => "a window",
                };
                self.share_that(target, title.into(), self.settings.sound);
                None
            }
            // They closed that meanwhile.
            Ok(Some(target)) => {
                target.end();
                None
            }
            Ok(None) => None,
            Err(why) => Some(format!("Your screen can't be shared: {why:#}.")),
        }
    }

    fn share_that(&mut self, target: Target, title: String, sound: bool) {
        let what = Wanted {
            target,
            title,
            sound,
            fps: self.settings.fps,
            bitrate: self.settings.mbps * 1_000_000,
            game: self.settings.game,
        };
        self.command(Command::Share(what.clone()));
        match &mut self.shared {
            // Nobody controls that yet.
            Some(shared) => (shared.what, shared.lent) = (what, None),
            none => {
                *none = Some(Shared {
                    what,
                    is_known: false,
                    viewers: Vec::new(),
                    lent: None,
                    stats: share::Stats::default(),
                });
            }
        }
        self.close_picker();
        self.show_shared();
    }

    pub fn set_share_fps(&mut self, index: i32) {
        self.settings.fps = SHARED_FPS[index as usize % SHARED_FPS.len()];
        self.show_settings();
    }

    pub fn set_share_bitrate(&mut self, index: i32) {
        self.settings.mbps = SHARED_MBPS[index as usize % SHARED_MBPS.len()];
        self.show_settings();
    }

    pub fn set_share_sound(&mut self, with: bool) {
        self.settings.sound = with;
        self.show_settings();
    }

    pub fn set_share_game(&mut self, game: bool) {
        self.settings.game = game;
        self.show_settings();
    }

    /// How it goes with what the user shares. Returns what to tell them, if there's anything.
    pub fn hear(&mut self, event: share::Event) -> Option<String> {
        let shared = self.shared.as_mut()?;
        match event {
            share::Event::Goes(stats) => {
                shared.stats = stats;
                self.show_shared();
                None
            }
            share::Event::Ended(why) => {
                self.stop_sharing();
                why.map(|why| format!("Your screen can't be shared: {why}."))
            }
            share::Event::Held(held) => {
                if let Some((_, holds)) = &mut shared.lent {
                    *holds = held;
                }
                self.show_shared();
                None
            }
            share::Event::TakenBack => {
                self.lend(None);
                None
            }
            share::Event::Blocked => Some(
                "Windows doesn't let anyone else move your mouse just now. Most likely, a program that runs as \
                 administrator is in front: they can go on once another one is."
                    .into(),
            ),
            share::Event::Refused(why) => {
                self.lend(None);
                why.map(|why| format!("You can't give control: {why}."))
            }
            share::Event::Give(..) => None,
        }
    }

    /// They watch what the user shares.
    pub fn set_viewers(&mut self, viewers: Vec<(SessionId, String)>) {
        if let Some(shared) = &mut self.shared {
            let watches = |(lent, _): &(SessionId, bool)| viewers.iter().any(|(id, _)| id == lent);
            shared.lent = shared.lent.filter(watches);
            shared.viewers = viewers;
            self.show_shared();
        }
    }

    /// The user lets someone who watches control what they share, or nobody anymore.
    pub fn lend(&mut self, viewer: Option<SessionId>) {
        if let Some(shared) = &mut self.shared {
            shared.lent = viewer.map(|viewer| (viewer, false));
            self.command(Command::Lend(viewer));
            self.show_shared();
        }
    }

    /// The server says that whom the user lent control to can't have it.
    pub fn not_lent(&mut self) {
        if let Some(shared) = &mut self.shared {
            shared.lent = None;
            self.show_shared();
        }
    }

    pub fn stop_sharing(&mut self) {
        if let Some(_shared) = self.shared.take() {
            #[cfg(target_arch = "wasm32")]
            _shared.what.target.end();
            self.command(Command::StopSharing);
            self.show_shared();
        }
    }

    fn show_shared(&self) {
        let window = self.window();
        let (title, stats) = match &self.shared {
            Some(shared) => (shared.what.title.as_str(), shared.describe()),
            None => ("", String::new()),
        };
        window.set_shared(title.into());
        window.set_shared_stats(stats.into());
        let rows = self.shared.iter().flat_map(Shared::rows);
        let lending = window.global::<Lending>();
        // (It's told twice per second how it goes, and buttons are to stay while they're used.)
        let rows: Vec<ViewerRow> = rows.collect();
        if !lending.get_viewers().iter().eq(rows.iter().cloned()) {
            lending.set_viewers(ModelRc::new(VecModel::from(rows)));
        }
        lending.set_whole(self.shares_screen());
        let shared = self.shared.as_ref();
        lending.set_possible(shared.is_some_and(|it| it.what.target.can_be_controlled()));
    }

    /// Whether the user lets someone control what they share.
    #[cfg(target_os = "linux")]
    pub fn is_lent(&self) -> bool {
        (self.shared.as_ref()).is_some_and(|shared| shared.lent.is_some())
    }

    /// Whether others see all of a screen of the user's.
    pub fn shares_screen(&self) -> bool {
        let shared = self.shared.as_ref();
        shared.is_some_and(|shared| matches!(shared.what.target, Target::Screen(_)))
    }

    /// There's no connection anymore, which ends all of it.
    pub fn end(&mut self) {
        self.stop_watching();
        self.stop_sharing();
        self.close_picker();
    }
}

impl Shared {
    /// Who watches, as the window shows it.
    fn rows(&self) -> impl Iterator<Item = ViewerRow> {
        self.viewers.iter().map(|(id, name)| {
            let lent = self.lent.filter(|(lent, _)| lent == id);
            ViewerRow {
                session: id.0.into(),
                name: name.as_str().into(),
                lent: lent.is_some(),
                holds: lent.is_some_and(|(_, holds)| holds),
            }
        })
    }

    fn describe(&self) -> String {
        let Self { viewers, stats, .. } = self;
        match viewers.len() {
            0 => "No viewers yet".into(),
            1 => format!("1 viewer · {}", rates(stats.fps, stats.bitrate)),
            n => format!("{n} viewers · {}", rates(stats.fps, stats.bitrate)),
        }
    }
}

fn rates(fps: f32, bitrate: u32) -> String {
    format!("{fps:.0} fps · {:.1} Mbps", f64::from(bitrate) / 1e6)
}

fn describe(size: Option<(u32, u32)>, stats: &watch::Stats) -> String {
    let mut words = Vec::new();
    if let Some((width, height)) = size {
        words.push(format!("{width}×{height}"));
    }
    words.push(rates(stats.fps, stats.bitrate));
    if let Some(latency) = stats.latency {
        words.push(format!("{} ms", latency.as_millis()));
    }
    if stats.loss >= 0.005 {
        words.push(format!("{:.0} % lost", stats.loss * 100.0));
    }
    words.join(" · ")
}

/// Which of the choices is closest to this.
fn nearest(choices: &[u32], to: u32) -> i32 {
    let closest = (0..choices.len()).min_by_key(|&i| choices[i].abs_diff(to));
    closest.unwrap_or(0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn it_tells_how_it_goes() {
        let mut stats = watch::Stats {
            fps: 59.7,
            bitrate: 12_340_000,
            latency: Some(Duration::from_micros(23_900)),
            loss: 0.001,
        };
        assert_eq!(
            describe(Some((1920, 1080)), &stats),
            "1920×1080 · 60 fps · 12.3 Mbps · 23 ms"
        );
        (stats.latency, stats.loss) = (None, 0.031);
        assert_eq!(describe(None, &stats), "60 fps · 12.3 Mbps · 3 % lost");
        assert_eq!(nearest(&SHARED_FPS, 60), 1);
        assert_eq!(WATCHED_FPS[USUAL_FPS], 60);
        assert_eq!(nearest(&SHARED_MBPS, 1000), 3);
    }
}
