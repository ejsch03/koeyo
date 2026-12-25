//! What happens when the user does something, or the server says something. All of it runs on
//! the window's thread.

pub mod calls;
pub mod drops;
mod files;
mod manage;
mod options;
mod setup;

use crate::{
    AppWindow, CommandRow, Crowd, Devices, Hub, Lending, MessageRow, Named, Page, Places, Prefs,
    Scale, Talk, Tips, Tunes, badge,
    chime::{self, Chime},
    crowd::People,
    ink::{self, Code, Ink, Parts},
    jukebox::{self, Jukebox},
    log::{self, Change, Log, Shown},
    marks::Sayings,
    media::{self, Decoded, Media},
    net::{self, Command, Event, Login},
    pictures::{BADGE, ICON, LARGE, MEMBER, Pictures},
    places::{Around, Calls, Layout},
    popup::Popups,
    rooms::Rooms,
    settings::{self, LOUDEST, Settings},
    stage::{Stage, is_used},
    theme, tray, voice,
    zoom::Zoom,
};
use koeyo_common::{
    net::Fingerprint,
    proto::{self, *},
};
use koeyo_screen::share;
#[cfg(target_os = "linux")]
use koeyo_screen::surface::Parent;
#[cfg(target_os = "linux")]
use slint::winit_030::winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use slint::{
    ComponentHandle, Model, ModelRc, ModelTracker, SharedString, Timer, TimerMode, VecModel, Weak,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            event::{ElementState, Ime, MouseButton, WindowEvent},
            platform::scancode::PhysicalKeyExtScancode,
        },
    },
};
#[cfg(target_os = "linux")]
use std::cell::Cell;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{
    mpsc::{self, UnboundedReceiver, UnboundedSender},
    oneshot,
};
use tracing::{error, warn};

/// Settings are saved once they stay like this for so long, if they change step by step.
const SAVE_AFTER: Duration = Duration::from_millis(500);

/// Without an answer to pings for this long, there's no route to the server.
const NO_ROUTE: Duration = Duration::from_millis(3500);

/// How long notes at the top show.
const TOAST: Duration = Duration::from_secs(3);

/// How often GIFs are looked at, to show their next picture.
const FRAME: Duration = Duration::from_millis(20);

/// By then, a window that lost the keyboard because it's being minimized is.
#[cfg(target_os = "linux")]
const MINIMIZED: Duration = Duration::from_millis(300);

/// How many times a lost connection is tried again, and how long it waits first.
const RECONNECTS: [u64; 5] = [2, 4, 8, 15, 30];

struct App {
    window: Weak<AppWindow>,
    commands: UnboundedSender<Command>,
    settings: Settings,
    /// Where the settings are kept, if they are.
    path: Option<PathBuf>,
    /// What the user logs in with, until that's done.
    entry: Option<Entry>,
    chat: Option<Chat>,
    stage: Stage,
    zoom: Rc<Zoom>,
    pictures: Rc<RefCell<Pictures>>,
    media: Media,
    /// How the messages show that do.
    sayings: Sayings,
    /// The fingerprint of the server that those are from.
    media_of: String,
    /// A newer koeyo's installer, once it's fetched and checked.
    update: Option<crate::update::Ready>,
    /// Messages that name the user in channels that they haven't looked at since.
    calls: Calls,
    popups: Popups,
    /// When one was last heard.
    called: Option<Instant>,
    /// Whom the person panel is about.
    person: Option<Who>,
    /// Whether the user wants to be heard and to hear, in whatever voice channel.
    muted: bool,
    deafened: bool,
    /// The ids of the devices that the window shows, without the system's choice.
    microphones: Vec<String>,
    speakers: Vec<String>,
    /// What the question in the middle of the window is for.
    asked: Option<manage::Asked>,
    /// While the user logs the bot in to Spotify, in their browser.
    waiting: Option<setup::Waiting>,
    /// Files that are fetched to be opened or saved.
    opening: HashSet<FileId>,
    saving: HashMap<FileId, PathBuf>,
    next_tag: u32,
    /// Lost connections are tried again so many times.
    reconnects: usize,
    reconnect: Timer,
    toast: Timer,
    frames: Timer,
}

struct Entry {
    address: String,
    /// The server's, when the user is asked whether it's the right one.
    fingerprint: Option<Fingerprint>,
    /// Whether it makes an account.
    registers: bool,
    /// Whether it logs in with what was kept, which is forgotten if the server says no.
    resuming: bool,
}

/// Whom the person panel is about.
#[derive(Clone, Copy)]
struct Who {
    user: UserId,
    session: Option<SessionId>,
}

/// A file to send with the next message.
struct Attachment {
    tag: u32,
    name: String,
    size: u64,
    slot: i32,
    /// Once it's sent.
    file: Option<FileId>,
    failed: bool,
}

impl Chat {
    /// Whoever queued what plays may move about in it, from its voice channel.
    fn seeking(&self) -> jukebox::Seeking {
        let by = self.jukebox.by();
        let there = self.jukebox.channel().is_some() && self.rooms.here() == self.jukebox.channel();
        let (can, tip) = match (
            by == Some(self.me.id),
            there,
            by.and_then(|by| self.people.name(by)),
        ) {
            (true, true, _) => (true, String::new()),
            (true, false, _) => (
                false,
                "Join its voice channel to jump around in it".to_owned(),
            ),
            (false, _, Some(name)) => (
                false,
                format!("Only {name}, who queued it, can jump around in it"),
            ),
            (false, _, None) => (false, String::new()),
        };
        jukebox::Seeking { can, tip }
    }
}

/// What the server told.
struct Chat {
    address: String,
    /// Its fingerprint.
    server: String,
    me: User,
    info: ServerInfo,
    /// What may be typed for the bot to do something.
    commands: Vec<proto::Command>,
    /// What's suggested for what's typed.
    suggested: Suggested,
    /// Where the mention starts for which the user wants no suggestions.
    hushed: Option<usize>,
    rooms: Rooms,
    layout: Layout,
    people: People,
    jukebox: Jukebox,
    logs: HashMap<ChannelId, Log>,
    /// The channel that shows.
    current: Option<ChannelId>,
    message_rows: Rc<VecModel<MessageRow>>,
    /// Since when each voice channel has had people in it.
    active: HashMap<ChannelId, Instant>,
    /// What an admin's drag would do, if they let go now.
    aim: Option<ToServer>,
    /// The channel that the user asked to join, until they're there.
    joining: Option<ChannelId>,
    /// When the user entered their voice channel, and when a ping last came back.
    entered: Option<Instant>,
    latency: Option<(Duration, Instant)>,
    /// What the next message answers.
    reply: Option<MessageId>,
    /// What the user changes instead of typing a new one, and what they had typed before.
    editing: Option<MessageId>,
    set_aside: String,
    /// What the user calls others, and the channels they don't care for.
    nicknames: HashMap<UserId, String>,
    muted: HashSet<ChannelId>,
    /// What the bot has to play music with, if there's a bot.
    music: Option<MusicSetup>,
    /// Messages that show that they were edited, of those that are about to come.
    edited: Vec<MessageId>,
    attachments: Vec<Attachment>,
    attachment_rows: Rc<VecModel<crate::Pending>>,
    /// What GIFs were last looked for, and what was found.
    gif_words: String,
    gifs: Vec<Gif>,
    /// Bots whose volume was set.
    leveled: HashSet<UserId>,
}

thread_local! {
    /// The app, for timers that call it back later.
    static APP: RefCell<Option<std::rc::Weak<RefCell<App>>>> = const { RefCell::new(None) };
}

/// The app, if it's still there and not busy.
fn with_app(act: impl FnOnce(&mut App)) {
    let app = APP.with(|app| app.borrow().as_ref().and_then(std::rc::Weak::upgrade));
    if let Some(app) = app
        && let Ok(mut app) = app.try_borrow_mut()
    {
        act(&mut app);
    }
}

/// The picture of what's watched may be out of sight now, or back: see
/// [`Stage::mind_who_looks`].
fn mind_who_looks() {
    Timer::single_shot(Duration::ZERO, || {
        with_app(|app| app.stage.mind_who_looks())
    });
}

/// What has a hint about it has this too, while it's hovered. The hint goes away with it.
struct Hint {
    window: Weak<AppWindow>,
    turn: i32,
}

impl Model for Hint {
    type Data = i32;

    fn row_count(&self) -> usize {
        0
    }

    fn row_data(&self, _: usize) -> Option<i32> {
        None
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &()
    }
}

impl Drop for Hint {
    fn drop(&mut self) {
        let (window, turn) = (self.window.clone(), self.turn);
        // (The window is busy with what's in it.)
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(window) = window.upgrade() {
                window.global::<Tips>().invoke_hide(turn);
            }
        });
    }
}

/// Everything in the window is this large from now on, in percent, as far as its screen has room
/// for that. (Once the window is done with what it's doing.)
fn zoom_to(percent: u32) {
    Timer::single_shot(Duration::ZERO, move || {
        let mut zoom = None;
        with_app(|app| zoom = Some(app.zoom.clone()));
        // (What moves in the window may have something to say to the app, so that's free.)
        if let Some(zoom) = zoom {
            let percent = zoom.set(percent);
            with_app(|app| app.zoomed(percent));
        }
    });
}

/// Shows the window for the first time, the way it's to be from the start. Or makes it ready for
/// that, if it's `hidden` at first.
async fn show(window: AppWindow, zoom: Rc<Zoom>, look: theme::Look, hidden: bool) {
    // (Before, Windows has nothing to have a size, nor a bar that takes colors.)
    #[cfg(windows)]
    {
        if let Err(e) = window.window().winit_window().await {
            warn!("the window is shown as it comes: {e}");
        }
        zoom.open();
        theme::title_bar(&window, &look);
    }
    if !hidden && let Err(e) = window.show() {
        error!("can't show the window: {e}");
        let _ = slint::quit_event_loop();
    }
    // Wayland has no window until it's shown: it comes in the size that it prefers, which is the
    // usual one, and then goes by its screen and what the user wants.
    #[cfg(not(windows))]
    match window.window().winit_window().await {
        Ok(_) => {
            zoom.apply();
            #[cfg(target_os = "linux")]
            {
                crate::wayland::start(&window);
                let is_told = matches!(crate::stage::parent(&window), Ok(Parent::X11(..)));
                window.global::<Prefs>().set_can_tell_minimized(is_told);
            }
            theme::title_bar(&window, &look);
        }
        Err(e) => warn!("the window is shown as it comes: {e}"),
    }
}

/// Shows the window, and connects it with the network. `at_start` is whether that's because the
/// computer started. Returns whether the window is hidden, then.
pub fn start(
    window: &AppWindow,
    commands: UnboundedSender<Command>,
    mut events: UnboundedReceiver<Event>,
    path: Option<PathBuf>,
    at_start: bool,
) -> bool {
    let settings = path
        .as_deref()
        .map_or_else(|| Ok(Settings::default()), Settings::load);
    let settings = settings.unwrap_or_else(|e| {
        window.set_error(format!("{e:#}").into());
        Settings::default()
    });
    window.set_address(settings.address.as_str().into());
    window.set_name(settings.name.as_str().into());
    window
        .global::<Prefs>()
        .set_keep_noise(settings.audio.keep_noise);
    options::show(window, &settings.preferences);
    options::show_system(window);
    // (Without the icon beside the clock, nothing would tell that it runs.)
    let hidden = at_start && settings.preferences.starts_hidden && tray::has_tray();
    window.global::<Hub>().set_looks(theme::rows());
    let updates = window.global::<crate::Updates>();
    updates.set_version(crate::update::version().into());
    updates.set_number(env!("CARGO_PKG_VERSION").into());
    let look = theme::find(&settings.theme);
    let intensity = settings.intensity(look.id);
    theme::apply(window, look, intensity);
    if let Some(font) = ink::font() {
        window.global::<crate::Theme>().set_mono(font.into());
    }
    let zoom = Rc::new(Zoom::new(window, settings.scale()));
    window.global::<Hub>().set_scale(settings.scale() as f32);
    let shown = show(
        window.clone_strong(),
        zoom.clone(),
        look.at(intensity),
        hidden,
    );
    slint::spawn_local(shown).expect("this is the window's thread");
    let (weak, hears, keys) = (window.as_weak(), zoom.clone(), commands.clone());
    #[cfg(target_os = "linux")]
    let held = Cell::default();
    window.window().on_winit_window_event(move |_, event| {
        if let Some(window) = weak.upgrade()
            && is_for_sharer(&window, event, &keys)
        {
            return EventResult::PreventDefault;
        }
        #[cfg(target_os = "linux")]
        if takes_back(event, &held) {
            Timer::single_shot(Duration::ZERO, || {
                with_app(|app| {
                    if app.stage.is_lent() {
                        app.stage.lend(None);
                        app.toast("You took control back.");
                    }
                });
            });
        }
        if hears.hear(event, zoom_to) {
            return EventResult::PreventDefault;
        }
        #[cfg(not(windows))]
        drops::hear(event);
        match event {
            // What's beside the window's own content goes along with that.
            WindowEvent::Resized(_) => {
                let weak = weak.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    with_app(|app| app.stage.place());
                    if let Some(window) = weak.upgrade() {
                        hide_minimized(&window);
                    }
                });
                mind_who_looks();
            }
            WindowEvent::Focused(true) => mind_who_looks(),
            // On X11, that's all that's heard of it, and it comes before the window is minimized.
            #[cfg(target_os = "linux")]
            WindowEvent::Focused(false) => {
                let weak = weak.clone();
                Timer::single_shot(MINIMIZED, move || {
                    if let Some(window) = weak.upgrade() {
                        hide_minimized(&window);
                    }
                });
            }
            WindowEvent::RedrawRequested => tray::drawing(),
            // Text takes these and tells nobody. (Once the window itself knows where that was.)
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Right,
                ..
            } => {
                let weak = weak.clone();
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(window) = weak.upgrade() {
                        let talk = window.global::<Talk>();
                        talk.set_right_clicks(talk.get_right_clicks().wrapping_add(1));
                    }
                });
            }
            _ => {}
        }
        EventResult::Propagate
    });

    let (decoded, mut decodes) = mpsc::unbounded_channel();
    let app = Rc::new(RefCell::new(App {
        window: window.as_weak(),
        stage: Stage::new(window.as_weak(), commands.clone(), settings.screen),
        zoom,
        pictures: Rc::new(RefCell::new(Pictures::new(pictures_folder()))),
        media: Media::new(decoded, || {
            // (The window is drawing: after that.)
            let _ = slint::invoke_from_event_loop(|| with_app(App::pictures_called));
        }),
        sayings: Sayings::new(Ink::new(|code, parts| {
            let _ = slint::invoke_from_event_loop(|| with_app(|app| app.inked(code, parts)));
        })),
        media_of: String::new(),
        update: None,
        commands,
        settings,
        path,
        entry: None,
        chat: None,
        calls: Calls::new(),
        popups: Popups::new(calls::open),
        called: None,
        person: None,
        muted: false,
        deafened: false,
        microphones: Vec::new(),
        speakers: Vec::new(),
        asked: None,
        waiting: None,
        opening: HashSet::new(),
        saving: HashMap::new(),
        next_tag: 0,
        // (The computer may not have a network yet: it's tried again, as if it had been lost.)
        reconnects: usize::from(at_start),
        reconnect: Timer::default(),
        toast: Timer::default(),
        frames: Timer::default(),
    }));
    APP.with(|kept| *kept.borrow_mut() = Some(Rc::downgrade(&app)));
    app.borrow().show_favorites();
    window
        .global::<Talk>()
        .set_images(app.borrow().media.images());
    let shown = window.as_weak();
    window
        .global::<Scale>()
        .on_fit(move |picture, width, height, whole| {
            let scale = shown
                .upgrade()
                .map_or(1.0, |window| window.window().scale_factor());
            media::fitted(&picture, (width * scale, height * scale), whole)
        });

    wire_window(window, &app);
    wire_globals(window, &app);
    let weak = window.as_weak();
    window.global::<Tips>().on_hold(move |turn| {
        ModelRc::new(Hint {
            window: weak.clone(),
            turn,
        })
    });
    window
        .global::<Hub>()
        .on_choose_scale(|percent| zoom_to(percent.max(0) as u32));

    // Each second: how long voice channels are in use, the route, what plays.
    let ticks = Timer::default();
    ticks.start(TimerMode::Repeated, Duration::from_secs(1), || {
        with_app(App::tick)
    });
    std::mem::forget(ticks);

    // Pictures that were decoded.
    let on = app.clone();
    slint::spawn_local(async move {
        while let Some(decoded) = decodes.recv().await {
            on.borrow_mut().decoded(decoded);
        }
    })
    .expect("this is the window's thread");

    // Back to where the user was, unless they logged out.
    app.borrow_mut().resume();

    // What the server says.
    slint::spawn_local(async move {
        while let Some(event) = events.recv().await {
            app.borrow_mut().hear(event);
        }
    })
    .expect("this is the window's thread");
    hidden
}

/// Whether that's Ctrl+Alt+Shift+Z, which takes control back from who has it. The desktop tells of
/// it whatever app is in front, if it does that at all: this is for the others, while it's koeyo.
/// (On Windows, `koeyo_screen` hears it by itself.)
#[cfg(target_os = "linux")]
fn takes_back(event: &WindowEvent, held: &Cell<ModifiersState>) -> bool {
    match event {
        WindowEvent::ModifiersChanged(now) => {
            held.set(now.state());
            false
        }
        WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } => {
            let all = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
            event.state == ElementState::Pressed
                && !event.repeat
                && event.physical_key == PhysicalKey::Code(KeyCode::KeyZ)
                && held.get().contains(all)
        }
        _ => false,
    }
}

/// What's done with the mouse or typed while the user controls what someone shares is for them,
/// and nothing here. (The window doesn't hear of it then, or shouldn't: see `koeyo_screen`'s
/// `control/take.rs`. On Wayland, it does all the same.) Whether that's what it is.
fn is_for_sharer(
    window: &AppWindow,
    event: &WindowEvent,
    commands: &UnboundedSender<Command>,
) -> bool {
    let lending = window.global::<Lending>();
    let (lent, holds) = (lending.get_lent(), lending.get_holds());
    match event {
        // (Those that winit makes up as the window comes to the front weren't pressed for this.)
        WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } if lent => {
            let is_pressed = event.state == ElementState::Pressed;
            if !event.repeat
                && let Some(scan) = event.physical_key.to_scancode()
            {
                let _ = commands.send(Command::Typed(scan, !is_pressed));
            }
            // (What's released may have been pressed before.)
            holds && is_pressed
        }
        WindowEvent::Ime(Ime::Preedit(..) | Ime::Commit(_)) => holds,
        #[cfg(target_os = "linux")]
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            ..
        }
        | WindowEvent::MouseWheel { .. }
        | WindowEvent::CursorMoved { .. } => holds,
        _ => false,
    }
}

/// Whether the user sees the messages of the channel that shows, as far as koeyo can tell.
fn looks_at_chat(window: &AppWindow) -> bool {
    window.get_chat_seen() && is_used(window)
}

/// Hides the window beside the clock once it's minimized, if that's what the user wants.
fn hide_minimized(window: &AppWindow) {
    let prefs = window.global::<Prefs>();
    let shown = window.window();
    // (Slint only looks when the window's size changes, which it doesn't on Linux.)
    let asked = shown.with_winit_window(|window| window.is_minimized());
    let is_minimized = asked.flatten().unwrap_or(false);
    if prefs.get_minimizes() && shown.is_visible() && is_minimized {
        prefs.invoke_hide();
    }
}

/// What the user does with the window's own properties.
fn wire_window(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let on = app.clone();
    window.on_log_in(move |register| on.borrow_mut().log_in(register));
    let on = app.clone();
    window.on_trust(move || on.borrow_mut().trust());
    let on = app.clone();
    window.on_leave(move || on.borrow_mut().leave());
    let on = app.clone();
    window.on_pick(move |channel| {
        let mut app = on.borrow_mut();
        let music = app
            .chat
            .as_ref()
            .and_then(|chat| chat.layout.music().map(|c| c.id));
        let channel = match channel {
            -1 => music,
            id => Some(ChannelId(id.into())),
        };
        if let Some(channel) = channel {
            app.pick(channel);
        }
    });
    let on = app.clone();
    window.on_post(move |body| on.borrow_mut().post(&body));
    let on = app.clone();
    window.on_load_older(move || on.borrow_mut().load());
    let on = app.clone();
    window.on_leave_room(move || on.borrow_mut().leave_room());
    let on = app.clone();
    window.on_toggle_mute(move || on.borrow_mut().toggle_mute());
    let on = app.clone();
    window.on_toggle_deafen(move || on.borrow_mut().toggle_deafen());
    let on = app.clone();
    window.on_watch(move |session| on.borrow_mut().watch(session));
    let on = app.clone();
    window.on_stop_watching(move || {
        let mut app = on.borrow_mut();
        app.stage.stop_watching();
        app.update_stage();
    });
    let on = app.clone();
    window.on_stream_moved(move || {
        on.borrow().stage.place();
        mind_who_looks();
    });
    let on = app.clone();
    window.on_toggle_full(move || on.borrow().stage.toggle_full());
    let on = app.clone();
    window.on_chat_pulled(move || on.borrow_mut().change(Stage::keep_chat_size));
    // Once a slider stays where it is.
    let (on, saving) = (app.clone(), Rc::new(Timer::default()));
    let save_soon = move || {
        let on = on.clone();
        saving.start(TimerMode::SingleShot, SAVE_AFTER, move || {
            on.borrow_mut().change(|_| {});
        });
    };
    let (on, save) = (app.clone(), save_soon.clone());
    window.on_set_volume(move |volume| {
        on.borrow_mut().stage.set_volume(volume);
        save();
    });
    let on = app.clone();
    window.on_close_person(move || on.borrow_mut().close_person());
    let (on, save) = (app.clone(), save_soon.clone());
    window.on_set_person_volume(move |volume| {
        let volume = u32::try_from(volume).unwrap_or(0).min(LOUDEST);
        on.borrow_mut()
            .change_person(|person| person.volume = volume);
        save();
    });
    let on = app.clone();
    window.on_set_person_muted(move |muted| {
        on.borrow_mut().change_person(|person| person.muted = muted);
        save_soon();
    });
    let (on, painting) = (app.clone(), Rc::new(Timer::default()));
    window.global::<Hub>().on_set_intensity(move |percent| {
        on.borrow_mut().set_intensity(percent);
        let on = on.clone();
        painting.start(TimerMode::SingleShot, SAVE_AFTER, move || {
            let mut app = on.borrow_mut();
            app.save();
            app.repaint();
        });
    });
    let on = app.clone();
    window.on_disconnect_person(move || on.borrow_mut().disconnect_person());
    let on = app.clone();
    window.on_set_person_admin(move |admin| on.borrow_mut().set_person_admin(admin));
    let on = app.clone();
    window.on_rename_person(move || on.borrow_mut().ask_rename_person());
    let (on, weak) = (app.clone(), window.as_weak());
    window.on_set_stream_quality(move |lines| {
        let window = weak.unwrap();
        let (fps, mbps) = (window.get_stream_fps(), window.get_stream_bitrate());
        on.borrow_mut().stage.set_quality(lines, fps, mbps);
    });
    let (on, weak) = (app.clone(), window.as_weak());
    window.on_set_stream_fps(move |fps| {
        let window = weak.unwrap();
        let (lines, mbps) = (window.get_stream_quality(), window.get_stream_bitrate());
        on.borrow_mut().stage.set_quality(lines, fps, mbps);
    });
    let (on, weak) = (app.clone(), window.as_weak());
    window.on_set_stream_bitrate(move |mbps| {
        let window = weak.unwrap();
        let (lines, fps) = (window.get_stream_quality(), window.get_stream_fps());
        on.borrow_mut().stage.set_quality(lines, fps, mbps);
    });
    let lending = window.global::<Lending>();
    let on = app.clone();
    lending.on_hold(move |hold| {
        let mut app = on.borrow_mut();
        // (It would take the place of some of the picture.)
        app.close_person();
        app.stage.hold(hold);
    });
    let on = app.clone();
    lending.on_lend(move |viewer, lend| {
        let viewer = u16::try_from(viewer).ok().filter(|_| lend);
        on.borrow_mut().stage.lend(viewer.map(SessionId));
    });
    let on = app.clone();
    window.on_show_picker(move || look_for_sources(on.clone()));
    let on = app.clone();
    window.on_close_picker(move || on.borrow().stage.close_picker());
    let on = app.clone();
    window.on_share(move || share(&on));
    let on = app.clone();
    window.on_stop_sharing(move || on.borrow_mut().stage.stop_sharing());
    let on = app.clone();
    window.on_set_share_fps(move |i| on.borrow_mut().change(|stage| stage.set_share_fps(i)));
    let on = app.clone();
    window.on_set_share_bitrate(move |i| {
        on.borrow_mut().change(|stage| stage.set_share_bitrate(i));
    });
    let on = app.clone();
    window.on_set_share_sound(move |with| {
        on.borrow_mut().change(|stage| stage.set_share_sound(with));
    });
    let on = app.clone();
    window.on_set_share_game(move |game| {
        on.borrow_mut().change(|stage| stage.set_share_game(game));
    });
    let on = app.clone();
    window.on_edited(move |typed, cursor| on.borrow_mut().suggest(&typed, cursor as usize));
    let talk = window.global::<Talk>();
    let on = app.clone();
    talk.on_name(move |index, typed, cursor| {
        let named = on.borrow_mut().name(index, &typed, cursor as usize);
        let (text, cursor) = named.unwrap_or((typed.into(), cursor as usize));
        Named {
            text: text.into(),
            cursor: cursor as i32,
        }
    });
    // (The window may say so while it's being filled: after that.)
    talk.on_show_enough(|slot, enough| {
        let _ =
            slint::invoke_from_event_loop(move || with_app(|app| app.show_enough(slot, enough)));
    });
    let on = app.clone();
    talk.on_name_nobody(move || on.borrow_mut().name_nobody());
    let on = app.clone();
    window.on_complete(move |index| on.borrow_mut().complete(index).into());
    // Others open files, or who knows what programs.
    window.on_is_web_link(|link| {
        let link = link.to_lowercase();
        link.starts_with("https://") || link.starts_with("http://")
    });
}

/// What the user does with the parts of the window that have globals of their own.
fn wire_globals(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let places = window.global::<Places>();
    let on = app.clone();
    places.on_pick(move |id| on.borrow_mut().pick(ChannelId(id.into())));
    let on = app.clone();
    places.on_join(move |id| on.borrow_mut().join(ChannelId(id.into())));
    let on = app.clone();
    places.on_toggle(move |id| {
        let mut app = on.borrow_mut();
        if let Some(chat) = &mut app.chat {
            chat.layout.toggle(CategoryId(id.into()));
        }
        app.show_places();
    });
    let on = app.clone();
    places.on_watch(move |session| on.borrow_mut().watch(session));
    let on = app.clone();
    places.on_person(move |session, y| {
        let Ok(session) = u16::try_from(session) else {
            return;
        };
        let mut app = on.borrow_mut();
        let user = app
            .chat
            .as_ref()
            .and_then(|chat| chat.rooms.member(SessionId(session)));
        if let Some(user) = user.map(|m| m.user.id) {
            app.show_person(user, false, y, true);
        }
    });
    let on = app.clone();
    places.on_bot(move |_, y| {
        let app = on.borrow();
        let window = app.window();
        window.set_bot_at(y);
        window.set_bot_shown(true);
    });
    let on = app.clone();
    places.on_add_category(move || on.borrow_mut().ask_add_category());
    let on = app.clone();
    places.on_add_channel(move |category, voice| {
        let category = (category >= 0).then(|| CategoryId(category.into()));
        on.borrow_mut().ask_add_channel(category, voice);
    });
    let on = app.clone();
    places.on_rename(move |kind, id| on.borrow_mut().ask_rename(kind, id.into()));
    let on = app.clone();
    places.on_remove(move |kind, id| on.borrow_mut().ask_remove(kind, id.into()));
    let on = app.clone();
    places.on_mute(move |id| on.borrow_mut().mute(ChannelId(id.into())));
    let on = app.clone();
    places.on_aim(move |index, upper| on.borrow_mut().aim(index, upper));
    let on = app.clone();
    places.on_drop(move |done| on.borrow_mut().drop_dragged(done));

    let crowd = window.global::<Crowd>();
    let on = app.clone();
    crowd.on_open(move |user, y| {
        on.borrow_mut()
            .show_person(UserId(user.into()), true, y, false)
    });
    let on = app.clone();
    crowd.on_more(move |user, y| {
        on.borrow_mut()
            .show_person(UserId(user.into()), true, y, true)
    });

    let tunes = window.global::<Tunes>();
    let on = app.clone();
    tunes.on_search(move |words| on.borrow_mut().music(|jukebox| jukebox.search(&words)));
    let on = app.clone();
    tunes.on_open(move |uri| on.borrow_mut().music(|jukebox| jukebox.open(&uri)));
    let on = app.clone();
    tunes.on_back(move || on.borrow_mut().music(Jukebox::back));
    let on = app.clone();
    tunes.on_forward(move || on.borrow_mut().music(Jukebox::forward));
    let on = app.clone();
    tunes.on_home(move || {
        on.borrow_mut().music(|jukebox| {
            jukebox.home();
            None
        });
    });
    let on = app.clone();
    tunes.on_enqueue(move |uri, next| {
        let uri = uri.to_string();
        on.borrow().tell(ToServer::Enqueue { uri, next });
    });
    let on = app.clone();
    tunes.on_control(move |what, index| {
        let control = match what {
            0 => Control::Pause,
            1 => Control::Resume,
            2 => Control::Skip,
            3 => Control::Shuffle,
            4 => Control::Clear,
            5 => Control::Remove(u32::try_from(index).unwrap_or(0)),
            _ => Control::Leave,
        };
        on.borrow().tell(ToServer::Control(control));
    });
    let on = app.clone();
    tunes.on_move(move |from, to| {
        if let (Ok(from), Ok(to)) = (u32::try_from(from), u32::try_from(to)) {
            on.borrow()
                .tell(ToServer::Control(Control::Move { from, to }));
        }
    });
    let on = app.clone();
    tunes.on_seek(move |fraction| on.borrow_mut().seek(fraction));

    // Newer koeyos, as they're looked for.
    let updates = window.global::<crate::Updates>();
    let looks = crate::update::watch(|state| {
        let _ = slint::invoke_from_event_loop(move || with_app(|app| app.update_is(state)));
    });
    match looks {
        Ok(looks) => updates.on_look(move || looks.now()),
        Err(why) => updates.set_why_not(why.into()),
    }
    let on = app.clone();
    updates.on_install(move || on.borrow().install_update());

    files::wire(window, app);
    manage::wire(window, app);
    options::wire(window, app);
    setup::wire(window, app);
}

/// Where pictures are kept.
fn pictures_folder() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("koeyo").join("pictures"))
}

/// Shows what there is to share, as it's found.
fn look_for_sources(app: Rc<RefCell<App>>) {
    if !koeyo_screen::SUPPORTED {
        return app
            .borrow()
            .toast("Sharing your screen isn't possible on this system yet.");
    }
    let (look, mut finds) = app.borrow_mut().stage.look();
    slint::spawn_local(async move {
        while let Some(found) = finds.recv().await {
            if !app.borrow_mut().stage.found(look, found) {
                return;
            }
        }
    })
    .expect("this is the window's thread");
}

/// Shares what's chosen.
#[cfg(not(target_os = "linux"))]
fn share(app: &Rc<RefCell<App>>) {
    app.borrow_mut().stage.share();
}

/// Has the desktop ask what exactly to share, and shares that.
#[cfg(target_os = "linux")]
fn share(app: &Rc<RefCell<App>>) {
    let Some(what) = app.borrow_mut().stage.ask() else {
        return;
    };
    let (tell, answer) = oneshot::channel();
    thread::spawn(move || tell.send(koeyo_screen::sources::ask(what)));
    let app = app.clone();
    slint::spawn_local(async move {
        let crashed = |_| Err(anyhow::anyhow!("something unexpected went wrong"));
        let answer = answer.await.unwrap_or_else(crashed);
        let mut app = app.borrow_mut();
        if let Some(why) = app.stage.answered(answer) {
            app.toast(&why);
        }
    })
    .expect("this is the window's thread");
}

/// Shows the microphones and speakers there are, once they're found.
fn look_for_devices(app: Rc<RefCell<App>>) {
    let (found, devices) = oneshot::channel();
    thread::spawn(move || found.send((voice::devices(true), voice::devices(false))));
    slint::spawn_local(async move {
        let Ok((mut microphones, mut speakers)) = devices.await else {
            return;
        };
        let mut app = app.borrow_mut();
        let (window, audio) = (app.window(), &app.settings.audio);
        let prefs = window.global::<Prefs>();
        prefs.set_microphones(devices_row(&mut microphones, audio.microphone.as_deref()));
        prefs.set_speakers(devices_row(&mut speakers, audio.speakers.as_deref()));
        app.microphones = microphones.into_iter().map(|(id, _)| id).collect();
        app.speakers = speakers.into_iter().map(|(id, _)| id).collect();
    })
    .expect("this is the window's thread");
}

/// Shows devices, given their ids and names. The one that's chosen is added if it isn't there.
fn devices_row(devices: &mut Vec<(String, String)>, chosen: Option<&str>) -> Devices {
    let current = chosen.map_or(0, |chosen| {
        let there = devices.iter().position(|(id, _)| id == chosen);
        let index = there.unwrap_or_else(|| {
            devices.push((
                chosen.to_owned(),
                "The one you chose (not connected)".into(),
            ));
            devices.len() - 1
        });
        index as i32 + 1
    });
    let names = devices.iter().map(|(_, name)| name.into());
    let names: VecModel<SharedString> = ["The system's choice".into()]
        .into_iter()
        .chain(names)
        .collect();
    Devices {
        names: ModelRc::new(names),
        current,
    }
}

/// The device that's chosen in what [`devices_row`] made.
fn choice(ids: &[String], index: i32) -> Option<String> {
    let index = usize::try_from(index).ok()?.checked_sub(1)?;
    ids.get(index).cloned()
}

impl App {
    fn window(&self) -> AppWindow {
        self.window
            .upgrade()
            .expect("the window lasts as long as its thread")
    }

    fn command(&self, command: Command) {
        // The thread only ends when the app does.
        let _ = self.commands.send(command);
    }

    fn tell(&self, message: ToServer) {
        self.command(Command::Tell(message));
    }

    fn save(&self) {
        if let Some(path) = &self.path
            && let Err(e) = self.settings.save(path)
        {
            warn!("can't save the settings: {e:#}");
        }
    }

    /// Everything in the window is this large now, in percent.
    fn zoomed(&mut self, percent: u32) {
        let window = self.window();
        window.global::<Hub>().set_scale(percent as f32);
        self.stage.place();
        self.toast(&format!("{percent} %"));
        if percent != self.settings.scale() {
            self.settings.set_scale(percent);
            self.save();
        }
    }

    /// A short note at the top, which goes away by itself.
    fn toast(&self, text: &str) {
        let window = self.window();
        window.set_toast(text.into());
        let weak = window.as_weak();
        self.toast.start(TimerMode::SingleShot, TOAST, move || {
            if let Some(window) = weak.upgrade() {
                window.set_toast("".into());
            }
        });
    }

    /// Changes how the user shares and watches, which is kept.
    fn change(&mut self, change: impl FnOnce(&mut Stage)) {
        change(&mut self.stage);
        self.settings.screen = self.stage.settings;
        self.save();
    }

    /// The user wants to watch someone.
    fn watch(&mut self, session: i32) {
        // (Before they're taken to where that's shared.)
        if !koeyo_screen::SUPPORTED {
            return self.toast("Watching a shared screen isn't possible on this system yet.");
        }
        let state = self.voice_state();
        let (Some(chat), Ok(session)) = (&mut self.chat, u16::try_from(session)) else {
            return;
        };
        let sharer = SessionId(session);
        if let Some(channel) = self.stage.watch(sharer, &mut chat.rooms, self.deafened) {
            chat.joining = Some(channel);
            self.tell(ToServer::Join { channel, state });
        }
    }

    /// Who's where changed, or who shares something, or whether the user hears.
    fn update_stage(&mut self) {
        if let Some(chat) = &mut self.chat {
            self.stage.update(&mut chat.rooms, self.deafened);
        }
    }

    /// Goes back to the form, with `error` if it isn't empty.
    fn back(&mut self, error: &str) {
        self.forget_calls();
        self.show_form(error);
    }

    fn show_form(&mut self, error: &str) {
        self.stage.end();
        self.close_person();
        self.close_setup();
        let chosen = self.chat.iter().flat_map(|chat| &chat.attachments);
        for slot in chosen.filter_map(|a| usize::try_from(a.slot).ok()) {
            self.media.forget(slot);
        }
        (self.entry, self.chat) = (None, None);
        let window = self.window();
        badge::show(&window, 0);
        window.set_page(Page::Form);
        window.set_busy(false);
        window.set_busy_text("".into());
        window.set_fingerprint("".into());
        window.set_notice("".into());
        window.set_draft("".into());
        window.set_room("".into());
        window.set_trouble("".into());
        window.set_bot_shown(false);
        window.set_suggestions(ModelRc::default());
        window.set_error(error.into());
        let hub = window.global::<Hub>();
        hub.set_shown(false);
        hub.set_voice(0);
        window.global::<crate::Ask>().set_shown(false);
        let prefs = window.global::<Prefs>();
        prefs.invoke_close();
        prefs.set_password_busy(false);
        let talk = window.global::<Talk>();
        talk.set_replying("".into());
        talk.set_editing(false);
        talk.set_mentions(ModelRc::default());
        talk.set_pending(ModelRc::default());
        talk.set_people(ModelRc::default());
        talk.set_gifs_shown(false);
        self.asked = None;
    }

    /// Logs in with what was kept, if the user didn't log out.
    fn resume(&mut self) {
        let address = self.settings.address.clone();
        let Some(token) = self
            .settings
            .token(&address)
            .filter(|_| !address.is_empty())
        else {
            return;
        };
        let known = match self.settings.server(&address) {
            Ok(known) => known,
            Err(why) => return self.back(&format!("{why:#}.")),
        };
        self.entry = Some(Entry {
            address: address.clone(),
            fingerprint: None,
            registers: false,
            resuming: true,
        });
        let window = self.window();
        window.set_error("".into());
        window.set_busy(true);
        window.set_busy_text(match self.reconnects {
            0 => "Logging in…".into(),
            _ => "Reconnecting…".into(),
        });
        self.command(Command::Connect(Login {
            address,
            known,
            hello: ToServer::Resume(token),
            audio: self.settings.audio.clone(),
        }));
    }

    fn log_in(&mut self, register: bool) {
        self.reconnect.stop();
        self.reconnects = 0;
        let window = self.window();
        let address = net::bare(&window.get_address()).to_owned();
        let credentials = Credentials {
            name: window.get_name().trim().to_owned(),
            password: window.get_password().into(),
        };
        // Without a password, what was kept may do.
        if !register
            && credentials.password.is_empty()
            && credentials.name == self.settings.name
            && address == self.settings.address
            && self.settings.token(&address).is_some()
        {
            return self.resume();
        }
        let hello = match register {
            true => ToServer::Register(NewAccount {
                credentials,
                sign_up_password: window.get_sign_up_password().trim().to_owned(),
            }),
            false => ToServer::LogIn(credentials),
        };
        let known = match self.check(&address, &hello) {
            Ok(known) => known,
            Err(why) => return self.back(&why),
        };
        self.entry = Some(Entry {
            address: address.clone(),
            fingerprint: None,
            registers: register,
            resuming: false,
        });
        window.set_error("".into());
        window.set_busy(true);
        window.set_busy_text("".into());
        self.command(Command::Connect(Login {
            address,
            known,
            hello,
            audio: self.settings.audio.clone(),
        }));
    }

    /// Whether what was entered may work: the fingerprint that the server has to have, if
    /// it's known, or else what's wrong.
    fn check(&self, address: &str, hello: &ToServer) -> Result<Option<Fingerprint>, String> {
        if address.is_empty() {
            return Err("Which server? Its address is missing.".into());
        }
        // (Whether these are right for an account, the server knows best.)
        if let ToServer::Register(new) = hello {
            check_name(&new.credentials.name)
                .and(check_password(&new.credentials.password))
                .map_err(|why| why.to_string())?;
            if new.sign_up_password.is_empty() {
                return Err(
                    "The sign-up password is missing. Ask whoever runs the server for it.".into(),
                );
            }
        }
        self.settings.server(address).map_err(|e| format!("{e:#}."))
    }

    /// The user says that the server is the right one.
    fn trust(&mut self) {
        let Some(entry) = &mut self.entry else { return };
        let Some(fingerprint) = entry.fingerprint.take() else {
            return;
        };
        self.settings.trust(&entry.address, fingerprint);
        self.save();
        self.window().set_fingerprint("".into());
        self.command(Command::Trust);
    }

    /// The user stops connecting, or gives up on reconnecting.
    fn leave(&mut self) {
        self.reconnect.stop();
        self.reconnects = 0;
        self.command(Command::Leave);
        self.back("");
    }

    /// The user logs out: what was kept doesn't log them in anymore.
    fn log_out(&mut self) {
        if let Some(chat) = &self.chat {
            let address = chat.address.clone();
            self.tell(ToServer::LogOut);
            self.settings.forget_token(&address);
            self.save();
        }
        self.window().set_password("".into());
        self.leave();
    }

    fn hear(&mut self, event: Event) {
        match event {
            // What was on its way when the user left doesn't matter anymore.
            _ if self.entry.is_none() && self.chat.is_none() => {}
            Event::Ended(why) => self.ended(&why),
            Event::Removed(why) => {
                let address = self.settings.address.clone();
                self.settings.forget_token(&address);
                self.save();
                self.back(&why);
            }
            Event::Refused(why) => {
                let entry = self.entry.as_ref();
                let resuming = entry.is_some_and(|entry| entry.resuming);
                let registers = entry.is_some_and(|entry| entry.registers);
                self.reconnect.stop();
                self.reconnects = 0;
                // What these mean to someone who had an account.
                if why == Refusal::NotAllowed {
                    return self.back("You were banned from this server.");
                }
                if why == Refusal::WrongSignUpPassword && !registers {
                    return self.back(
                        "You were removed from this server. To come back, make an account again: with the same name \
                         and password, and with the server's sign-up password.",
                    );
                }
                if resuming && why == Refusal::WrongLogin {
                    let address = self.settings.address.clone();
                    self.settings.forget_token(&address);
                    self.save();
                    return self.back("It's been a while: log in again.");
                }
                self.back(&why.to_string());
            }
            Event::Unknown(fingerprint) => {
                if let Some(entry) = &mut self.entry {
                    entry.fingerprint = Some(fingerprint);
                    self.window()
                        .set_fingerprint(fingerprint.to_string().into());
                }
            }
            Event::Heard(ToClient::Welcome {
                you,
                session,
                categories,
                channels,
                in_voice,
                server,
                commands,
                people,
                active,
                queue,
                token,
            }) => {
                let mut pictures = self.pictures.borrow_mut();
                pictures.set_scale(self.window().window().scale_factor());
                pictures.start_over();
                drop(pictures);
                let rooms = Rooms::new(session, in_voice, self.pictures.clone());
                let mut layout = Layout::default();
                layout.set(categories, channels);
                let now = Instant::now();
                let since = |(channel, ms): (ChannelId, u64)| {
                    (
                        channel,
                        now.checked_sub(Duration::from_millis(ms)).unwrap_or(now),
                    )
                };
                let active = active.into_iter().map(since).collect();
                self.welcome(Welcome {
                    you,
                    rooms,
                    layout,
                    info: server,
                    commands,
                    people: People::new(people),
                    jukebox: Jukebox::new(queue),
                    active,
                    token,
                });
            }
            Event::Talks(who, talks) => {
                if let Some(chat) = &mut self.chat {
                    chat.rooms.talks(who, talks);
                }
            }
            Event::Trouble(trouble) => self.window().set_trouble(trouble.into()),
            Event::Shares(event) => {
                if event == share::Event::TakenBack {
                    self.toast("You took control back.");
                }
                if let Some(why) = self.stage.hear(event) {
                    self.window().set_notice(why.into());
                }
            }
            Event::Viewers(viewers) => {
                let rooms = self.chat.as_ref().map(|chat| &chat.rooms);
                let name = |id: SessionId| {
                    let member = rooms.and_then(|rooms| rooms.member(id));
                    (
                        id,
                        member.map_or_else(|| "Someone".into(), |m| m.user.name.clone()),
                    )
                };
                self.stage
                    .set_viewers(viewers.into_iter().map(name).collect());
            }
            Event::Watches(sharer, event) => self.stage.see(sharer, event),
            Event::Fetched(what, content) => self.fetched(what, content),
            Event::Latency(took) => {
                if let Some(chat) = &mut self.chat {
                    chat.latency = Some((took, Instant::now()));
                }
                self.show_voice();
            }
            Event::Heard(message) => self.hear_chat(message),
        }
        self.ask_for_pictures();
    }

    /// Asks for the pictures and files that are to show.
    fn ask_for_pictures(&mut self) {
        for id in self.pictures.borrow_mut().wanted() {
            self.tell(ToServer::GetPicture(id));
        }
        for fetch in self.media.wanted() {
            self.command(Command::Fetch(fetch));
        }
    }

    /// The connection ended: it's tried again, if it was lost.
    fn ended(&mut self, why: &str) {
        let was_in = self.chat.is_some();
        let was_resuming = self.entry.as_ref().is_some_and(|entry| entry.resuming);
        let address = self.settings.address.clone();
        let can_resume = self.settings.token(&address).is_some();
        self.show_form(why);
        let lost = was_in || was_resuming && self.reconnects > 0;
        let wait = RECONNECTS.get(self.reconnects).copied();
        let (true, true, Some(wait)) = (can_resume, lost, wait) else {
            self.reconnects = 0;
            return self.forget_calls();
        };
        // (It's the same server, so what called the user still does.)
        self.reconnects += 1;
        let window = self.window();
        window.set_busy(true);
        window.set_busy_text(format!("Reconnecting in {wait} s…").into());
        self.reconnect
            .start(TimerMode::SingleShot, Duration::from_secs(wait), || {
                with_app(App::resume);
            });
    }

    /// Shows the user's own picture, and the server's.
    fn show_pictures(&self) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        let mut pictures = self.pictures.borrow_mut();
        let (initial, color) = log::looks(&chat.me);
        window.set_my_initial(initial);
        window.set_my_color(color);
        window.set_my_picture(pictures.image(chat.me.picture, BADGE));
        window.set_my_large_picture(pictures.image(chat.me.picture, LARGE));
        let hub = window.global::<Hub>();
        hub.set_icon(pictures.image(chat.info.icon, ICON));
        hub.set_large_icon(pictures.image(chat.info.icon, LARGE));
        let bot = chat.people.bot();
        hub.set_has_bot(bot.is_some());
        hub.set_bot_name(bot.map_or("", |b| b.name.as_str()).into());
        hub.set_bot_picture(pictures.image(bot.and_then(|b| b.picture), LARGE));
    }

    /// Suggests the commands that what's typed may become, or whom an `@` at the cursor may
    /// name.
    fn suggest(&mut self, typed: &str, cursor: usize) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        // Those it mentions stand out, as they will in the message.
        let mentions = log::typed_spans(typed, &chat.people.names());
        let talk = window.global::<Talk>();
        if !talk.get_mentions().iter().eq(mentions.iter().cloned()) {
            talk.set_mentions(ModelRc::new(VecModel::from(mentions)));
        }
        let naming = log::naming(typed, cursor);
        if naming.is_none() {
            chat.hushed = None;
        }
        let (start, commands) = suggestions(&chat.commands, typed);
        let suggested = match naming.filter(|(at, _)| Some(*at) != chat.hushed) {
            _ if !commands.is_empty() => Suggested::Commands(start, commands),
            Some((at, name)) => {
                let people = chat.people.named(name, chat.me.id);
                Suggested::People(at, people.into_iter().take(MOST_NAMED).collect())
            }
            None => Suggested::Nothing,
        };
        if suggested == chat.suggested {
            return;
        }
        let command = |&i: &usize| {
            let command: &proto::Command = &chat.commands[i];
            CommandRow {
                name: command.name.as_str().into(),
                takes: command.takes.as_deref().unwrap_or_default().into(),
                about: command.about.as_str().into(),
            }
        };
        let light = window.global::<crate::Theme>().get_light();
        let mut pictures = self.pictures.borrow_mut();
        let person = |&id: &UserId| {
            Some(
                chat.people
                    .row(chat.people.get(id)?, &mut pictures, MEMBER, light),
            )
        };
        let (commands, people): (Vec<_>, Vec<_>) = match &suggested {
            Suggested::Nothing => Default::default(),
            Suggested::Commands(_, commands) => {
                (commands.iter().map(command).collect(), Vec::new())
            }
            Suggested::People(_, people) => {
                (Vec::new(), people.iter().filter_map(person).collect())
            }
        };
        window.set_suggestions(ModelRc::new(VecModel::from(commands)));
        let talk = window.global::<Talk>();
        talk.set_chosen(0);
        talk.set_people(ModelRc::new(VecModel::from(people)));
        chat.suggested = suggested;
    }

    /// What's typed, and where the cursor is, once the mention there names one of those who are
    /// suggested.
    fn name(&mut self, index: i32, typed: &str, cursor: usize) -> Option<(String, usize)> {
        self.window()
            .global::<Talk>()
            .set_people(ModelRc::default());
        let chat = self.chat.as_mut()?;
        let Suggested::People(at, people) = std::mem::take(&mut chat.suggested) else {
            return None;
        };
        let name = chat
            .people
            .name(*people.get(usize::try_from(index).ok()?)?)?;
        log::with_name(typed, at, cursor, name)
    }

    /// The user wants no suggestions for the mention that they type.
    fn name_nobody(&mut self) {
        self.window()
            .global::<Talk>()
            .set_people(ModelRc::default());
        let Some(chat) = &mut self.chat else { return };
        if let Suggested::People(at, _) = std::mem::take(&mut chat.suggested) {
            chat.hushed = Some(at);
        }
    }

    /// What's typed once it's one of the suggested commands.
    fn complete(&mut self, index: i32) -> String {
        let window = self.window();
        let Some(chat) = &mut self.chat else {
            return String::new();
        };
        window.set_suggestions(ModelRc::default());
        let Suggested::Commands(start, suggested) = std::mem::take(&mut chat.suggested) else {
            return String::new();
        };
        let command = usize::try_from(index).ok().and_then(|i| suggested.get(i));
        match command {
            Some(&i) => format!("{start}{} ", chat.commands[i].name),
            None => start,
        }
    }

    fn welcome(&mut self, welcome: Welcome) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        self.reconnect.stop();
        self.reconnects = 0;
        let window = self.window();
        window.set_me(welcome.you.name.as_str().into());
        window.set_password("".into());
        window.set_sign_up_password("".into());
        window.set_busy(false);
        window.set_busy_text("".into());
        // (It's known since before the password was sent.)
        let server = self.settings.server(&entry.address).ok().flatten();
        let server = server.map_or_else(String::new, |fingerprint| fingerprint.to_string());
        self.settings.keep_token(&entry.address, &welcome.token);
        // (The name they have now: they may have changed it elsewhere.)
        (self.settings.address, self.settings.name) =
            (entry.address.clone(), welcome.you.name.clone());
        window.set_name(welcome.you.name.as_str().into());
        self.save();

        if self.media_of != server {
            self.media.start_over();
            self.media_of = server.clone();
        }
        let mut rooms = welcome.rooms;
        rooms.plays(welcome.jukebox.is_playing());
        for (who, person) in self.settings.people(&server) {
            rooms.silence(who, person.muted);
            self.command(Command::Level(who, person.level()));
        }
        let message_rows = Rc::new(VecModel::default());
        window.set_messages(ModelRc::from(message_rows.clone()));
        let attachment_rows = Rc::new(VecModel::default());
        let talk = window.global::<Talk>();
        talk.set_pending(ModelRc::from(attachment_rows.clone()));
        talk.set_replying("".into());
        talk.set_editing(false);
        talk.set_gifs(ModelRc::default());
        let places = window.global::<Places>();
        places.set_rows(welcome.layout.rows());
        window.global::<Crowd>().set_rows(welcome.people.rows());
        window.global::<Tunes>().set_queue(welcome.jukebox.rows());
        let hub = window.global::<Hub>();
        hub.set_address(entry.address.as_str().into());
        hub.set_fingerprint(server.as_str().into());
        hub.set_bans(ModelRc::default());
        hub.set_bot_connected(false);
        let first = welcome.layout.first_text();
        self.chat = Some(Chat {
            editing: None,
            set_aside: String::new(),
            nicknames: self.settings.nicknames(&server),
            muted: self.settings.muted(&server),
            music: None,
            edited: Vec::new(),
            address: entry.address,
            server,
            me: welcome.you,
            info: welcome.info,
            commands: welcome.commands,
            suggested: Default::default(),
            hushed: None,
            rooms,
            layout: welcome.layout,
            people: welcome.people,
            jukebox: welcome.jukebox,
            logs: HashMap::new(),
            current: None,
            message_rows,
            active: welcome.active,
            aim: None,
            joining: None,
            entered: None,
            latency: None,
            reply: None,
            attachments: Vec::new(),
            attachment_rows,
            gif_words: String::new(),
            gifs: Vec::new(),
            leveled: HashSet::new(),
        });
        self.level_bots();
        self.show_server();
        self.show_role();
        window.set_page(Page::Chat);
        self.show_pictures();
        self.show_tunes();
        if let Some(first) = first {
            self.pick(first);
        }
        self.after_voice();
    }

    /// Bots are quieter until the user says otherwise.
    fn level_bots(&mut self) {
        let Some(chat) = &mut self.chat else { return };
        let bots: Vec<UserId> = chat
            .people
            .bots()
            .filter(|bot| !chat.leveled.contains(bot))
            .collect();
        for bot in bots {
            let sound = self.settings.person(&chat.server, bot, true);
            chat.leveled.insert(bot);
            let _ = self.commands.send(Command::Level(bot, sound.level()));
        }
    }

    /// Shows the server's name.
    fn show_server(&self) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        let hub = window.global::<Hub>();
        let name = chat.info.name.as_deref().unwrap_or("koeyo");
        hub.set_name(name.into());
        let initial: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
        hub.set_initial(initial.into());
    }

    /// Shows what the user may do, as their role allows.
    fn show_role(&self) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        let role = chat.me.role;
        window.global::<Places>().set_admin(role >= Role::Admin);
        window.global::<Hub>().set_role(match role {
            Role::Member => 0,
            Role::Admin => 1,
            Role::Owner => 2,
        });
    }

    /// Shows one of the channels.
    fn pick(&mut self, channel: ChannelId) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let Some(picked) = chat.layout.channel(channel) else {
            return;
        };
        if picked.kind == ChannelKind::Voice {
            return self.join(channel);
        }
        let music = picked.kind == ChannelKind::Music;
        window.set_channel(picked.name.as_str().into());
        window.set_music(music);
        let editing = chat.editing.is_some() && chat.current != Some(channel);
        if editing {
            self.end_edit();
        }
        let Some(chat) = &mut self.chat else { return };
        if chat.current != Some(channel) {
            chat.reply = None;
            window.global::<Talk>().set_replying("".into());
        }
        if let Some(left) = chat.current.replace(channel).filter(|c| *c != channel)
            && let Some(log) = chat.logs.get_mut(&left)
        {
            log.settle();
        }
        let log = chat.logs.entry(channel).or_default();
        log.unread = false;
        let loaded = log.is_loaded();
        self.show_all();
        window.invoke_show_newest();
        if !loaded {
            self.load();
        }
        self.see();
        self.show_places();
        if music {
            self.show_tunes();
        }
    }

    /// Asks for the channel's newest messages, or the next older ones.
    fn load(&mut self) {
        let Some(chat) = &mut self.chat else { return };
        let Some(channel) = chat.current else { return };
        if let Some(before) = chat.logs.entry(channel).or_default().ask() {
            self.tell(ToServer::History { channel, before });
        }
    }

    /// Whether what was typed is on its way.
    fn post(&mut self, typed: &str) -> bool {
        let window = self.window();
        let Some(chat) = &mut self.chat else {
            return false;
        };
        let Some(channel) = chat.current else {
            return false;
        };
        if let Some(message) = chat.editing {
            self.finish_edit(message, typed);
            return false;
        }
        if chat
            .attachments
            .iter()
            .any(|a| a.file.is_none() && !a.failed)
        {
            window.set_notice("Just a moment: the files are still being sent.".into());
            return false;
        }
        let files: Vec<FileId> = chat.attachments.iter().filter_map(|a| a.file).collect();
        let posted = match files.is_empty() {
            true => clean_body(typed),
            false => Some(clean_body_or_none(typed))
                .filter(|body| body.chars().count() <= MAX_BODY)
                .ok_or(Refusal::BadBody),
        };
        // Enter on nothing needs no lecture.
        let notice = match &posted {
            Err(why) if !typed.trim().is_empty() => why.to_string(),
            _ => String::new(),
        };
        window.set_notice(notice.into());
        let Ok(body) = posted else { return false };
        let reply = chat.reply.take();
        let sent = std::mem::take(&mut chat.attachments);
        chat.attachment_rows.set_vec(Vec::new());
        for slot in sent.iter().filter_map(|a| usize::try_from(a.slot).ok()) {
            self.media.forget(slot);
        }
        window.global::<Talk>().set_replying("".into());
        self.tell(ToServer::Post {
            channel,
            body,
            reply,
            files,
        });
        self.suggest("", 0);
        true
    }

    fn voice_state(&self) -> VoiceState {
        VoiceState {
            muted: self.muted || self.deafened,
            deafened: self.deafened,
        }
    }

    fn join(&mut self, channel: ChannelId) {
        let state = self.voice_state();
        let Some(chat) = &mut self.chat else { return };
        if chat.rooms.here() == Some(channel) {
            return;
        }
        chat.joining = Some(channel);
        self.tell(ToServer::Join { channel, state });
        self.after_voice();
    }

    fn leave_room(&mut self) {
        if let Some(chat) = &mut self.chat {
            chat.joining = None;
        }
        self.tell(ToServer::Leave);
        self.after_voice();
    }

    fn toggle_mute(&mut self) {
        // Who wants to talk wants to hear the others too.
        self.muted = !self.voice_state().muted;
        self.deafened = false;
        self.set_voice_state();
    }

    fn toggle_deafen(&mut self) {
        self.deafened = !self.deafened;
        self.set_voice_state();
    }

    fn set_voice_state(&mut self) {
        let (window, state) = (self.window(), self.voice_state());
        window.set_muted(state.muted);
        window.set_deafened(state.deafened);
        if self.chat.is_some() {
            self.tell(ToServer::SetVoiceState(state));
        }
        self.update_stage();
    }

    fn set_audio(&self) {
        self.save();
        self.command(Command::Audio(self.settings.audio.clone()));
    }

    /// Plays a chime, unless the user doesn't want to hear anything.
    fn chime(&self, chime: Chime) {
        let level = settings::level(self.settings.preferences.chimes);
        if !self.deafened && level > 0.0 {
            chime::play(chime, level, self.settings.audio.speakers.clone());
        }
    }

    /// Each second.
    fn tick(&mut self) {
        let was_seen = self.see();
        let Some(chat) = &self.chat else { return };
        if was_seen || !chat.active.is_empty() {
            self.show_places();
        }
        self.show_voice();
        let window = self.window();
        if let Some(chat) = &self.chat
            && chat.jukebox.is_playing()
        {
            let tunes = window.global::<Tunes>();
            let seeking = chat.seeking();
            chat.jukebox.show_playing(
                &tunes,
                &mut self.pictures.borrow_mut(),
                Instant::now(),
                &seeking,
            );
        }
        // GIFs don't move where nobody sees them, nor while another app is used.
        let seen = window.window().is_visible() && !window.window().is_minimized();
        if !seen || !is_used(&window) {
            self.frames.stop();
        } else if self.media.is_moving() {
            self.start_frames();
        }
        self.media.tidy(seen, Instant::now());
        // The window is on another screen, with more or fewer pixels to each logical one, or the
        // user wants everything larger or smaller. (Not for what makes no difference.)
        let scale = window.window().scale_factor();
        if seen && (self.pictures.borrow().scale() - scale).abs() > 0.001 {
            self.pictures.borrow_mut().set_scale(scale);
            self.show_everything();
        }
    }

    /// Has GIFs move, until none of them is on the screen.
    fn start_frames(&self) {
        if self.frames.running() || !is_used(&self.window()) {
            return;
        }
        self.frames.start(TimerMode::Repeated, FRAME, || {
            with_app(|app| {
                if !is_used(&app.window()) || !app.media.tick(Instant::now()) {
                    app.frames.stop();
                }
            });
        });
    }

    /// Enough of a picture is on the screen for it to move, or not anymore.
    fn show_enough(&mut self, slot: i32, enough: bool) {
        if usize::try_from(slot).is_ok_and(|slot| self.media.show_enough(slot, enough)) {
            self.start_frames();
        }
    }

    /// Pictures that were gone, or GIFs that rested, are on the screen again.
    fn pictures_called(&mut self) {
        if self.media.called() {
            self.start_frames();
        }
        self.ask_for_pictures();
    }

    fn decoded(&mut self, decoded: Decoded) {
        self.media.decoded(decoded);
        if self.media.is_moving() {
            self.start_frames();
        }
    }

    /// Shows how it goes in the voice channel.
    fn show_voice(&self) {
        let window = self.window();
        let hub = window.global::<Hub>();
        let Some(chat) = &self.chat else {
            hub.set_voice(0);
            return;
        };
        let now = Instant::now();
        let since_entered = |longer: Duration| {
            chat.entered
                .is_some_and(|entered| now.duration_since(entered) > longer)
        };
        let state = match (chat.rooms.here(), chat.joining, chat.latency) {
            (None, Some(_), _) => 1,
            (None, None, _) => 0,
            (Some(_), _, Some((took, at))) if chat.entered.is_some_and(|entered| at > entered) => {
                hub.set_latency(format!("{} ms", took.as_millis()).into());
                hub.set_kbps(format!("{} kbps", voice::KBPS).into());
                match now.duration_since(at) > NO_ROUTE {
                    true => 4,
                    false => 3,
                }
            }
            (Some(_), _, _) => match since_entered(NO_ROUTE) {
                true => 4,
                false => 2,
            },
        };
        hub.set_voice(state);
    }

    /// Shows the channels on the left.
    fn show_places(&self) {
        let Some(chat) = &self.chat else { return };
        let calls = chat.layout.show(&Around {
            rooms: &chat.rooms,
            logs: &chat.logs,
            calls: &self.calls,
            current: chat.current,
            active: &chat.active,
            muted: &chat.muted,
            now: Instant::now(),
        });
        badge::show(&self.window(), calls);
    }

    /// Shows who's on the server.
    fn show_crowd(&self) {
        let Some(chat) = &self.chat else { return };
        let light = self.window().global::<crate::Theme>().get_light();
        let playing = chat
            .jukebox
            .playing()
            .map_or(String::new(), |m| m.title.clone());
        chat.people.show(
            &chat.rooms,
            &mut self.pictures.borrow_mut(),
            light,
            &playing,
            &chat.nicknames,
        );
    }

    /// Shows what looking for a newer koeyo is at, or what came of it.
    fn update_is(&mut self, state: crate::update::State) {
        use crate::update::State;
        let window = self.window();
        let updates = window.global::<crate::Updates>();
        updates.set_looking(matches!(state, State::Looking | State::Fetching(_)));
        updates.set_failed(matches!(state, State::Failed(_)));
        let said = match state {
            State::Looking => "Looking for a newer one…".into(),
            State::Fetching(version) => format!("Getting koeyo {version}…"),
            State::Newest => {
                self.update = None;
                updates.set_ready(false);
                let long_clock = self.settings.preferences.long_clock;
                let now = log::clock(&jiff::ZonedDateTime::now(), long_clock);
                format!("This is the newest one. (Looked at {now}.)")
            }
            State::Ready(ready) => {
                self.update_ready(ready);
                "There's a newer one.".into()
            }
            State::Failed(why) => why,
        };
        updates.set_said(said.into());
    }

    /// A newer koeyo was fetched and checked.
    fn update_ready(&mut self, ready: crate::update::Ready) {
        let window = self.window();
        let updates = window.global::<crate::Updates>();
        let named = crate::update::named(&ready.manifest.version, Some(ready.manifest.build));
        updates.set_ready_version(named.into());
        updates.set_by_hand(ready.by_hand());
        updates.set_ready(true);
        self.update = Some(ready);
    }

    /// It installs, which closes this koeyo; the new one starts. (Or the user is shown where to
    /// get it.)
    fn install_update(&self) {
        let Some(ready) = &self.update else { return };
        match ready.install() {
            Ok(true) => drop(slint::quit_event_loop()),
            Ok(false) => {}
            Err(e) => self
                .window()
                .set_notice(format!("The update can't be installed: {e:#}.").into()),
        }
    }

    /// The user clicked so far along the song that plays.
    fn seek(&mut self, fraction: f32) {
        let Some(chat) = &mut self.chat else { return };
        if !chat.seeking().can {
            return;
        }
        if let Some(to) = chat.jukebox.seek(fraction) {
            self.tell(ToServer::Control(Control::Seek(to)));
            self.show_tunes();
        }
    }

    /// Shows the music, and what was looked for.
    fn show_tunes(&self) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        let tunes = window.global::<Tunes>();
        chat.jukebox.show(
            &tunes,
            &mut self.pictures.borrow_mut(),
            Instant::now(),
            &chat.seeking(),
        );
        let channel = chat.jukebox.channel().and_then(|c| chat.layout.channel(c));
        tunes.set_channel(channel.map_or("", |c| c.name.as_str()).into());
        let words = chat.jukebox.words();
        if !words.is_empty() && tunes.get_words().trim() != words {
            tunes.set_words(words.into());
        }
    }

    /// Something to do with the music browser, then what it needs from the server.
    fn music(&mut self, act: impl FnOnce(&mut Jukebox) -> Option<ToServer>) {
        let Some(chat) = &mut self.chat else { return };
        if let Some(ask) = act(&mut chat.jukebox) {
            self.tell(ask);
        }
        self.show_tunes();
        self.ask_for_pictures();
    }

    /// Makes the rows that show messages: all of them, or the last.
    fn shown_rows(&mut self, all: bool) -> Option<(Vec<MessageRow>, bool, bool)> {
        let window = self.window();
        let theme = window.global::<crate::Theme>();
        let (light, accent) = (theme.get_light(), theme.get_accent());
        let accent = format!(
            "#{:02x}{:02x}{:02x}",
            accent.red(),
            accent.green(),
            accent.blue()
        );
        let chat = self.chat.as_mut()?;
        let channel = chat.current?;
        let names = chat.people.names();
        let mut pictures = self.pictures.borrow_mut();
        let scale = pictures.scale();
        let mut shown = Shown {
            me: &chat.me,
            names: &names,
            pictures: &mut pictures,
            media: &mut self.media,
            sayings: &mut self.sayings,
            scale,
            light,
            admin: chat.me.role >= Role::Admin,
            accent,
            today: jiff::ZonedDateTime::now().date(),
            long_clock: self.settings.preferences.long_clock,
        };
        let log = chat.logs.entry(channel).or_default();
        let rows = match all {
            true => log.rows(&mut shown),
            false => log.last_row(&mut shown).into_iter().collect(),
        };
        Some((rows, log.is_loaded(), log.has_more()))
    }

    /// Code that messages have can show in its colors now.
    fn inked(&mut self, code: Code, parts: Parts) {
        if self.sayings.inked(code, parts) {
            self.refresh();
        }
    }

    /// Shows the channel's messages anew.
    fn show_all(&mut self) {
        let Some((rows, loaded, more)) = self.shown_rows(true) else {
            return;
        };
        let window = self.window();
        window.set_loaded(loaded);
        window.set_more(more);
        if let Some(chat) = &self.chat {
            chat.message_rows.set_vec(rows);
        }
    }

    /// Brings the messages that show up to date, where they changed.
    fn refresh(&mut self) {
        let Some((rows, _, more)) = self.shown_rows(true) else {
            return;
        };
        self.window().set_more(more);
        let Some(chat) = &self.chat else { return };
        let shown = &chat.message_rows;
        for (i, row) in rows.iter().enumerate() {
            match shown.row_data(i) {
                Some(before) if before == *row => {}
                Some(_) => shown.set_row_data(i, row.clone()),
                None => shown.push(row.clone()),
            }
        }
        while shown.row_count() > rows.len() {
            shown.remove(rows.len());
        }
    }

    /// Shows that many messages before the others, which stay where they are.
    fn show_older(&mut self, added: usize) {
        let Some((rows, _, more)) = self.shown_rows(true) else {
            return;
        };
        let window = self.window();
        let Some(chat) = &self.chat else { return };
        let shown = &chat.message_rows;
        for (i, row) in rows.into_iter().take(added + 1).enumerate() {
            match i < added {
                true => shown.insert(i, row),
                // What was the first isn't anymore, so it may show differently.
                false => shown.set_row_data(i, row),
            }
        }
        window.set_more(more);
        window.invoke_keep_place(added as i32);
    }

    /// Pictures came, which may show anywhere.
    fn show_everything(&mut self) {
        if let Some(chat) = &self.chat {
            chat.rooms.show();
        }
        self.refresh();
        self.show_pictures();
        self.show_crowd();
        self.show_tunes();
        self.fill_person();
    }

    fn hear_chat(&mut self, message: ToClient) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        match message {
            ToClient::Posted(message) => {
                let id = message.channel;
                let is_current = chat.current == Some(id);
                let is_seen = is_current && looks_at_chat(&window);
                let (number, author) = (message.id, message.author.id);
                let mine = author == chat.me.id;
                let names = chat.people.names();
                let calls = !is_seen && log::calls(&message.body, author, &chat.me, &names);
                let log = chat.logs.entry(id).or_default();
                let change = log.posted(message);
                if change == Change::None {
                    return;
                }
                if !mine && !is_current {
                    log.unread = true;
                }
                // Whether the line above what's new is elsewhere now, or gone.
                let moved = match () {
                    () if mine => self.has_seen(id, number, true),
                    () if is_seen => false,
                    () => log.unseen(MessageId(number.0 - 1)),
                };
                // (Those from before the connection was lost are known.)
                let known = self.calls.get(&id).is_some_and(|c| c.contains(&number));
                if calls && !known {
                    self.called(id, number);
                }
                if !is_current {
                    return self.show_places();
                }
                match change {
                    Change::Added if moved => self.refresh(),
                    Change::Added => {
                        if let Some((rows, _, _)) = self.shown_rows(false)
                            && let Some(chat) = &self.chat
                        {
                            chat.message_rows.extend(rows);
                        }
                    }
                    _ => self.show_all(),
                }
                window.invoke_follow();
                if calls {
                    self.show_places();
                }
            }
            ToClient::History {
                channel,
                messages,
                more,
            } => {
                let edited = std::mem::take(&mut chat.edited);
                let log = chat.logs.entry(channel).or_default();
                log.were_edited(edited);
                let (older, had) = (log.is_loaded(), log.len());
                log.loaded(messages, more);
                let added = log.len() - had;
                if chat.current != Some(channel) {
                    return;
                }
                if older {
                    self.show_older(added);
                } else {
                    self.show_all();
                    window.invoke_show_newest();
                }
                if self.see() {
                    self.show_places();
                }
            }
            ToClient::Missed(missed) => self.missed(missed),
            ToClient::Seen { channel, message } => {
                self.has_seen(channel, message, false);
            }
            ToClient::NotPosted { body, why, .. } => {
                window.set_notice(format!("Your message wasn't sent. {why}").into());
                if window.get_draft().is_empty() {
                    window.set_draft(body.into());
                }
            }
            ToClient::InVoice(member) => {
                let here = chat.rooms.here();
                let before = chat.rooms.member(member.session).map(|m| m.channel);
                let me = member.session == chat.rooms.me();
                let (channel, bot) = (member.channel, member.user.bot);
                let shares = chat.rooms.starts_sharing(&member);
                chat.rooms.entered(member);
                let moved = before != Some(channel);
                if me && moved {
                    chat.joining = None;
                    chat.entered = Some(Instant::now());
                    chat.latency = None;
                    self.chime(Chime::Joined);
                } else if moved && here == Some(channel) {
                    self.chime(Chime::Came);
                } else if moved && here.is_some() && before == here {
                    self.chime(Chime::Went);
                } else if shares {
                    self.chime(Chime::Shares);
                }
                if bot {
                    self.level_bots();
                }
                self.after_voice();
            }
            ToClient::OutOfVoice(who) => {
                let here = chat.rooms.here();
                let there = chat.rooms.member(who).map(|m| m.channel);
                let me = who == chat.rooms.me();
                chat.rooms.left(who);
                if me {
                    chat.entered = None;
                    chat.latency = None;
                    self.chime(Chime::Left);
                } else if here.is_some() && there == here {
                    self.chime(Chime::Went);
                }
                self.after_voice();
            }
            ToClient::NotJoined(why) => {
                chat.joining = None;
                window.set_notice(format!("You can't join. {why}").into());
                self.after_voice();
            }
            ToClient::Changed(user) => {
                chat.rooms.changed(&user);
                chat.people.changed(&user);
                let current = chat.current;
                let mut shown = false;
                for (channel, log) in &mut chat.logs {
                    shown |= log.changed(&user) && Some(*channel) == current;
                }
                let me = user.id == chat.me.id;
                if me {
                    let renamed = chat.me.name != user.name;
                    window.set_me(user.name.as_str().into());
                    chat.me = user;
                    self.show_role();
                    if renamed && let Some(chat) = &self.chat {
                        // (It's what they log in with, too.)
                        let name = chat.me.name.clone();
                        window.set_name(name.as_str().into());
                        // (Another one may have been taken.)
                        window.set_notice("".into());
                        self.toast(&format!("You go by {name} now, also to log in."));
                        self.settings.name = name;
                        self.save();
                    }
                }
                if shown || me {
                    self.refresh();
                }
                self.show_pictures();
                self.show_crowd();
                self.show_music_setup();
                self.fill_person();
            }
            ToClient::Edited {
                channel,
                message,
                body,
                shows,
            } => {
                let log = chat.logs.entry(channel).or_default();
                if log.edited(message, &body, shows) && chat.current == Some(channel) {
                    self.refresh();
                    window.invoke_follow();
                }
            }
            ToClient::WereEdited(messages) => chat.edited = messages,
            ToClient::Gone(user) => self.gone(user),
            ToClient::Bans(bans) => self.show_bans(bans),
            ToClient::MusicSetup { has, wanted } => self.music_setup(has, wanted),
            ToClient::SpotifyPage(page) => self.spotify_page(&page),
            ToClient::MusicSetUp(done) => self.music_set_up(done),
            ToClient::PasswordChanged(done) => self.password_changed(done),
            ToClient::Picture { id, content } => {
                if self.pictures.borrow_mut().arrived(id, content) {
                    self.show_everything();
                }
            }
            ToClient::PictureRefused(why) => {
                window.set_notice(format!("That picture wasn't taken. {why}").into());
            }
            ToClient::Server(info) => {
                chat.info = info;
                self.show_server();
                self.show_pictures();
            }
            ToClient::Online { user, online } => {
                chat.people.online(user, online);
                self.show_crowd();
            }
            ToClient::Active { channel, for_ms } => {
                match for_ms {
                    Some(ms) => {
                        let now = Instant::now();
                        let since = now.checked_sub(Duration::from_millis(ms)).unwrap_or(now);
                        chat.active.insert(channel, since);
                    }
                    None => {
                        chat.active.remove(&channel);
                    }
                }
                self.show_places();
            }
            ToClient::Disconnected { by } => {
                self.toast(&format!(
                    "{} disconnected you from the voice channel.",
                    by.name
                ));
            }
            ToClient::NotDone(why) => {
                if why == Refusal::CannotControl {
                    self.stage.not_lent();
                }
                window.set_notice(why.to_string().into());
            }
            ToClient::Lent { sharer, loan } => {
                if let Some(name) = self.stage.lent(sharer, loan.is_some()) {
                    self.toast(&match loan {
                        Some(_) => format!("{name} lets you control what they share."),
                        None => format!("{name} took control back."),
                    });
                }
            }
            ToClient::Channels {
                categories,
                channels,
            } => {
                chat.layout.set(categories, channels);
                let gone = chat
                    .current
                    .is_none_or(|c| chat.layout.channel(c).is_none());
                let first = chat.layout.first_text();
                if gone && let Some(first) = first {
                    self.pick(first);
                }
                if let Some(chat) = &self.chat
                    && let Some(current) = chat.current.and_then(|c| chat.layout.channel(c))
                {
                    window.set_channel(current.name.as_str().into());
                }
                self.show_places();
            }
            ToClient::Found { words, found } => {
                chat.jukebox.found(words, found);
                self.show_tunes();
            }
            ToClient::Browsed { uri, found } => {
                chat.jukebox.browsed(uri, found);
                self.show_tunes();
            }
            ToClient::Queue(queue) => {
                chat.jukebox.set_queue(queue);
                chat.rooms.plays(chat.jukebox.is_playing());
                self.show_tunes();
                self.show_crowd();
            }
            ToClient::Uploaded { tag, file } => self.uploaded(tag, file),
            ToClient::Reacted {
                channel,
                message,
                reactions,
            } => {
                let log = chat.logs.entry(channel).or_default();
                if log.reacted(message, reactions) && chat.current == Some(channel) {
                    self.refresh();
                    window.invoke_follow();
                }
            }
            ToClient::Deleted { channel, message } => {
                let calls = self.calls.get_mut(&channel);
                let called = calls.is_some_and(|calls| calls.remove(&message));
                self.popups.deleted(message);
                let log = chat.logs.entry(channel).or_default();
                if log.deleted(message) && chat.current == Some(channel) {
                    let row = chat
                        .message_rows
                        .iter()
                        .position(|row| row.id == message.0 as i32);
                    if let Some(row) = row {
                        chat.message_rows.remove(row);
                    }
                    if chat.reply == Some(message) {
                        chat.reply = None;
                        window.global::<Talk>().set_replying("".into());
                    }
                    if chat.editing == Some(message) {
                        self.end_edit();
                    }
                    self.refresh();
                    window.invoke_follow_shorter();
                }
                if called {
                    self.show_places();
                }
            }
            ToClient::Gifs { words, found } => self.found_gifs(words, found),
            // (The network's thread sees to who watches.)
            ToClient::Welcome { .. }
            | ToClient::Refused(_)
            | ToClient::Watched { .. }
            | ToClient::Unwatched(_)
            | ToClient::Room(_) => {}
        }
    }

    /// Someone entered or left a voice channel, or the user is on their way.
    fn after_voice(&mut self) {
        let window = self.window();
        if let Some(chat) = &self.chat {
            let here = chat.rooms.here().and_then(|c| chat.layout.channel(c));
            let joining = chat.joining.and_then(|c| chat.layout.channel(c));
            let shown = here.or(joining).map_or("", |c| c.name.as_str());
            if here.is_none() {
                window.set_trouble("".into());
            }
            window.set_room(shown.into());
        }
        self.check_person();
        self.update_stage();
        self.show_places();
        self.show_crowd();
        self.show_voice();
    }
}

/// What's suggested while the user types.
#[derive(Debug, Default, PartialEq)]
enum Suggested {
    #[default]
    Nothing,
    /// Commands, after what starts them.
    Commands(String, Vec<usize>),
    /// Whom the mention that starts there may name.
    People(usize, Vec<UserId>),
}

/// How many people are suggested at most.
const MOST_NAMED: usize = 8;

/// What a welcome brings, made ready.
struct Welcome {
    you: User,
    rooms: Rooms,
    layout: Layout,
    info: ServerInfo,
    commands: Vec<proto::Command>,
    people: People,
    jukebox: Jukebox,
    active: HashMap<ChannelId, Instant>,
    token: Token,
}

/// The commands that what's typed may become, and what they start with: `/` or the prefix.
fn suggestions(commands: &[proto::Command], typed: &str) -> (String, Vec<usize>) {
    let prefixed = || {
        let (start, rest) = typed.split_at_checked(PREFIX.len())?;
        start.eq_ignore_ascii_case(PREFIX).then_some((PREFIX, rest))
    };
    let started = typed.strip_prefix('/').map(|rest| ("/", rest));
    let Some((start, word)) = started.or_else(prefixed) else {
        return Default::default();
    };
    // Once there's more than the command, it's known.
    if word.chars().any(char::is_whitespace) {
        return Default::default();
    }
    let word = word.to_lowercase();
    let commands = commands.iter().enumerate();
    let found = commands.filter(|(_, command)| command.name.starts_with(&word));
    let found: Vec<_> = found.map(|(i, _)| i).collect();
    match found.is_empty() {
        true => Default::default(),
        false => (start.to_owned(), found),
    }
}

/// Whether a key that was pressed types something into the message.
fn is_typing(text: &str) -> bool {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        // Keys such as arrows come as characters of the private use area.
        (Some(c), None) => !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_suggested_while_they_are_typed() {
        let command = |name: &str| proto::Command {
            name: name.into(),
            takes: None,
            about: String::new(),
        };
        let commands = [
            command("play"),
            command("playnext"),
            command("pause"),
            command("skip"),
        ];
        let suggested = |typed| suggestions(&commands, typed);
        assert_eq!(suggested("/"), ("/".into(), vec![0, 1, 2, 3]));
        assert_eq!(suggested("/PL"), ("/".into(), vec![0, 1]));
        assert_eq!(suggested("S.pa"), ("s.".into(), vec![2]));
        for nothing in ["", "hi", "/play song", "/x", "s", "so. what"] {
            assert_eq!(suggested(nothing), Default::default(), "{nothing}");
        }
    }

    #[test]
    fn chosen_devices_stay_chosen() {
        let there = || {
            vec![
                ("a".to_owned(), "A".to_owned()),
                ("b".to_owned(), "B".to_owned()),
            ]
        };
        for (chosen, index) in [(None, 0), (Some("a"), 1), (Some("b"), 2), (Some("gone"), 3)] {
            let mut devices = there();
            let row = devices_row(&mut devices, chosen);
            assert_eq!(row.current, index);
            assert_eq!(row.names.row_count(), devices.len() + 1);
            let ids: Vec<_> = devices.into_iter().map(|(id, _)| id).collect();
            assert_eq!(choice(&ids, index).as_deref(), chosen);
        }
        assert_eq!(choice(&[], -1), None);
    }

    #[test]
    fn only_characters_are_typed() {
        for typed in ["a", "É", "1", " ", "😀", "?"] {
            assert!(is_typing(typed), "{typed:?}");
        }
        for not in ["", "\n", "\t", "\u{1b}", "\u{f702}", "ab"] {
            assert!(!is_typing(not), "{not:?}");
        }
    }
}
