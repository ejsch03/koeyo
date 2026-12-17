//! What happens when the user does something, or the server says something. All of it runs on
//! the window's thread.

use crate::{
    AppWindow, ChannelRow, CommandRow, Devices, MessageRow, Page, PersonRow,
    log::{self, Change, Log},
    net::{self, Command, Event, Login},
    pictures::{self, BADGE, LARGE, Pictures},
    rooms::Rooms,
    settings::{LOUDEST, Person, Settings},
    stage::Stage,
    voice,
};
use koeyo_common::{
    net::Fingerprint,
    proto::{self, *},
};
use slint::{
    ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak,
};
use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, thread, time::Duration};
use tokio::sync::{
    mpsc::{UnboundedReceiver, UnboundedSender},
    oneshot,
};
use tracing::warn;

/// Settings are saved once they stay like this for so long, if they change step by step.
const SAVE_AFTER: Duration = Duration::from_millis(500);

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
    pictures: Rc<RefCell<Pictures>>,
    /// Whose volume the user adjusts.
    person: Option<SessionId>,
    /// Whether the user wants to be heard and to hear, in whatever voice channel.
    muted: bool,
    deafened: bool,
    /// The ids of the devices that the window shows, without the system's choice.
    microphones: Vec<String>,
    speakers: Vec<String>,
}

struct Entry {
    address: String,
    name: String,
    /// The server's, when the user is asked whether it's the right one.
    fingerprint: Option<Fingerprint>,
}

/// What the server told.
struct Chat {
    /// Its fingerprint.
    server: String,
    me: User,
    /// Its picture.
    icon: Option<PictureId>,
    /// What may be typed for the bot to do something, and which of those are suggested for
    /// what's typed, after what it starts with.
    commands: Vec<proto::Command>,
    suggested: (String, Vec<usize>),
    pictures: Rc<RefCell<Pictures>>,
    rooms: Rooms,
    /// Those for text.
    channels: Vec<Channel>,
    logs: HashMap<ChannelId, Log>,
    /// Which of `channels` shows.
    current: usize,
    channel_rows: Rc<VecModel<ChannelRow>>,
    message_rows: Rc<VecModel<MessageRow>>,
}

/// Connects the window with the network.
pub fn start(
    window: &AppWindow,
    commands: UnboundedSender<Command>,
    mut events: UnboundedReceiver<Event>,
    path: Option<PathBuf>,
) {
    let settings = path
        .as_deref()
        .map_or_else(|| Ok(Settings::default()), Settings::load);
    let settings = settings.unwrap_or_else(|e| {
        window.set_error(format!("{e:#}").into());
        Settings::default()
    });
    window.set_address(settings.address.as_str().into());
    window.set_name(settings.name.as_str().into());
    window.set_keep_noise(settings.audio.keep_noise);
    let app = Rc::new(RefCell::new(App {
        window: window.as_weak(),
        stage: Stage::new(window.as_weak(), commands.clone(), settings.screen),
        pictures: Rc::new(RefCell::new(Pictures::new(pictures_folder()))),
        commands,
        settings,
        path,
        entry: None,
        chat: None,
        person: None,
        muted: false,
        deafened: false,
        microphones: Vec::new(),
        speakers: Vec::new(),
    }));

    // What the user does.
    let on = app.clone();
    window.on_log_in(move |register| on.borrow_mut().log_in(register));
    let on = app.clone();
    window.on_trust(move || on.borrow_mut().trust());
    let on = app.clone();
    window.on_leave(move || on.borrow_mut().leave());
    let on = app.clone();
    window.on_pick(move |channel| on.borrow_mut().pick(channel as usize));
    let on = app.clone();
    window.on_post(move |body| on.borrow_mut().post(&body));
    let on = app.clone();
    window.on_load_older(move || on.borrow_mut().load());
    let on = app.clone();
    window.on_join(move |room| on.borrow().join(room as usize));
    let on = app.clone();
    window.on_leave_room(move || on.borrow().command(Command::Tell(ToServer::Leave)));
    let on = app.clone();
    window.on_toggle_mute(move || on.borrow_mut().toggle_mute());
    let on = app.clone();
    window.on_toggle_deafen(move || on.borrow_mut().toggle_deafen());
    let on = app.clone();
    window.on_show_audio(move || look_for_devices(on.clone()));
    let on = app.clone();
    window.on_choose_microphone(move |index| {
        let mut app = on.borrow_mut();
        app.settings.audio.microphone = choice(&app.microphones, index);
        app.set_audio();
    });
    let on = app.clone();
    window.on_choose_speakers(move |index| {
        let mut app = on.borrow_mut();
        app.settings.audio.speakers = choice(&app.speakers, index);
        app.set_audio();
    });
    let on = app.clone();
    window.on_set_keep_noise(move |keep| {
        let mut app = on.borrow_mut();
        app.settings.audio.keep_noise = keep;
        app.set_audio();
    });
    let on = app.clone();
    window.on_watch(move |session| on.borrow_mut().watch(session));
    let on = app.clone();
    window.on_stop_watching(move || {
        let mut app = on.borrow_mut();
        app.stage.stop_watching();
        app.update_stage();
    });
    let on = app.clone();
    window.on_stream_moved(move || on.borrow().stage.place());
    let on = app.clone();
    window.on_toggle_full(move || on.borrow().stage.toggle_full());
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
    window.on_show_person(move |session| on.borrow_mut().show_person(session));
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
    let (on, weak) = (app.clone(), window.as_weak());
    window.on_set_stream_quality(move |lines| {
        let fps = weak.unwrap().get_stream_fps();
        on.borrow_mut().stage.set_quality(lines, fps);
    });
    let (on, weak) = (app.clone(), window.as_weak());
    window.on_set_stream_fps(move |fps| {
        let lines = weak.unwrap().get_stream_quality();
        on.borrow_mut().stage.set_quality(lines, fps);
    });
    let on = app.clone();
    window.on_show_picker(move || look_for_sources(on.clone()));
    let on = app.clone();
    window.on_close_picker(move || on.borrow().stage.close_picker());
    let on = app.clone();
    window.on_share(move || on.borrow_mut().stage.share());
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
    window.on_choose_picture(move || choose_picture(on.clone()));
    let on = app.clone();
    window.on_remove_picture(move || {
        on.borrow().command(Command::Tell(ToServer::SetPicture(None)));
    });
    let on = app.clone();
    window.on_edited(move |typed| on.borrow_mut().suggest(&typed));
    let on = app.clone();
    window.on_complete(move |index| on.borrow_mut().complete(index).into());
    // Others open files, or who knows what programs.
    window.on_is_web_link(|link| {
        let link = link.to_lowercase();
        link.starts_with("https://") || link.starts_with("http://")
    });

    // What the server says.
    slint::spawn_local(async move {
        while let Some(event) = events.recv().await {
            app.borrow_mut().hear(event);
        }
    })
    .expect("this is the window's thread");
}

/// Where pictures are kept.
fn pictures_folder() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("koeyo").join("pictures"))
}

/// Lets the user choose their picture, and sends it once it's made into one.
fn choose_picture(app: Rc<RefCell<App>>) {
    let window = app.borrow().window();
    if window.get_picture_busy() {
        return;
    }
    window.set_picture_busy(true);
    let dialog = rfd::FileDialog::new()
        .set_title("Choose your picture")
        .add_filter("Pictures", &["jpg", "jpeg", "png", "webp", "gif"])
        .set_parent(&window.window().window_handle());
    let (tell, told) = oneshot::channel();
    thread::spawn(move || {
        let chosen = dialog.pick_file().map(|path| pictures::prepare(&path));
        let _ = tell.send(chosen);
    });
    slint::spawn_local(async move {
        let chosen = told.await.ok().flatten();
        let mut app = app.borrow_mut();
        app.window().set_picture_busy(false);
        match chosen {
            Some(Ok(picture)) => app.set_picture(picture),
            // (What's under that is for developers.)
            Some(Err(e)) => app.window().set_notice(e.to_string().into()),
            None => {}
        }
    })
    .expect("this is the window's thread");
}

/// Shows what there is to share, as it's found.
fn look_for_sources(app: Rc<RefCell<App>>) {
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
        window.set_microphones(devices_row(&mut microphones, audio.microphone.as_deref()));
        window.set_speakers(devices_row(&mut speakers, audio.speakers.as_deref()));
        window.set_keep_noise(audio.keep_noise);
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

    fn save(&self) {
        if let Some(path) = &self.path
            && let Err(e) = self.settings.save(path)
        {
            warn!("can't save the settings: {e:#}");
        }
    }

    /// Changes how the user shares and watches, which is kept.
    fn change(&mut self, change: impl FnOnce(&mut Stage)) {
        change(&mut self.stage);
        self.settings.screen = self.stage.settings;
        self.save();
    }

    /// The user wants to watch someone.
    fn watch(&mut self, session: i32) {
        let (Some(chat), Ok(session)) = (&mut self.chat, u16::try_from(session)) else {
            return;
        };
        let sharer = SessionId(session);
        if let Some(channel) = self.stage.watch(sharer, &mut chat.rooms, self.deafened) {
            let state = self.voice_state();
            self.command(Command::Tell(ToServer::Join { channel, state }));
        }
    }

    /// The user wants someone else louder or quieter, or not at all.
    fn show_person(&mut self, session: i32) {
        let (Some(chat), Ok(session)) = (&self.chat, u16::try_from(session)) else {
            return;
        };
        let Some(member) = chat.rooms.other(SessionId(session)) else {
            return;
        };
        let Person { volume, muted } = self.settings.person(&chat.server, member.user.id);
        let window = self.window();
        window.set_person(PersonRow {
            name: member.user.name.as_str().into(),
            volume: volume.min(LOUDEST) as i32,
            muted,
        });
        window.set_person_shown(true);
        self.person = Some(member.session);
    }

    fn close_person(&mut self) {
        if self.person.take().is_some() {
            self.window().set_person_shown(false);
        }
    }

    /// Changes how the one sounds whom the window shows.
    fn change_person(&mut self, change: impl FnOnce(&mut Person)) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let Some(member) = self.person.and_then(|who| chat.rooms.other(who)) else {
            return;
        };
        let who = member.user.id;
        let mut person = self.settings.person(&chat.server, who);
        change(&mut person);
        self.settings.set_person(&chat.server, who, person);
        chat.rooms.silence(who, person.muted);
        window.set_person(PersonRow {
            volume: person.volume as i32,
            muted: person.muted,
            ..window.get_person()
        });
        self.command(Command::Level(who, person.level()));
    }

    /// Whoever the window shows may have left.
    fn check_person(&mut self) {
        let there = |who| self.chat.as_ref()?.rooms.other(who);
        if self.person.is_some_and(|who| there(who).is_none()) {
            self.close_person();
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
        self.stage.end();
        self.close_person();
        (self.entry, self.chat) = (None, None);
        let window = self.window();
        window.set_page(Page::Form);
        window.set_busy(false);
        window.set_fingerprint("".into());
        window.set_notice("".into());
        window.set_draft("".into());
        window.set_room("".into());
        window.set_trouble("".into());
        window.set_audio_shown(false);
        window.set_picture_shown(false);
        window.set_suggestions(ModelRc::default());
        window.set_server_icon(Image::default());
        window.set_error(error.into());
    }

    fn log_in(&mut self, register: bool) {
        let window = self.window();
        let address = net::bare(&window.get_address()).to_owned();
        let credentials = Credentials {
            name: window.get_name().trim().to_owned(),
            password: window.get_password().into(),
        };
        let name = credentials.name.clone();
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
            name,
            fingerprint: None,
        });
        window.set_error("".into());
        window.set_busy(true);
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

    fn leave(&mut self) {
        self.command(Command::Leave);
        self.back("");
    }

    fn hear(&mut self, event: Event) {
        match event {
            // What was on its way when the user left doesn't matter anymore.
            _ if self.entry.is_none() && self.chat.is_none() => {}
            Event::Ended(why) => self.back(&why),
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
                channels,
                in_voice,
                icon,
                commands,
            }) => {
                let mut pictures = self.pictures.borrow_mut();
                pictures.scale = self.window().window().scale_factor();
                pictures.start_over();
                drop(pictures);
                let voice = |c: &Channel| c.kind == ChannelKind::Voice;
                let (voice, text) = channels.into_iter().partition(voice);
                let rooms = Rooms::new(session, voice, in_voice, self.pictures.clone());
                self.welcome(you, text, rooms, icon, commands);
            }
            Event::Talks(who, talks) => {
                if let Some(chat) = &mut self.chat {
                    chat.rooms.talks(who, talks);
                }
            }
            Event::Trouble(trouble) => self.window().set_trouble(trouble.into()),
            Event::Shares(event) => {
                if let Some(why) = self.stage.hear(event) {
                    self.window().set_notice(why.into());
                }
            }
            Event::Viewers(viewers) => self.stage.set_viewers(viewers),
            Event::Watches(sharer, event) => self.stage.see(sharer, event),
            Event::Heard(message) => self.hear_chat(message),
        }
        for id in self.pictures.borrow_mut().wanted() {
            self.command(Command::Tell(ToServer::GetPicture(id)));
        }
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
        window.set_server_icon(pictures.image(chat.icon, BADGE));
    }

    /// The user chose a picture, which is ready to be sent.
    fn set_picture(&mut self, picture: Vec<u8>) {
        if self.chat.is_none() {
            return;
        }
        // It shows as soon as the server says it's theirs.
        let id = PictureId::of(&picture);
        self.pictures.borrow_mut().arrived(id, Some(picture.clone()));
        self.command(Command::Tell(ToServer::SetPicture(Some(picture))));
    }

    /// Suggests the commands that what's typed may become.
    fn suggest(&mut self, typed: &str) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        let suggested = suggestions(&chat.commands, typed);
        if suggested == chat.suggested {
            return;
        }
        let row = |&i: &usize| {
            let command: &proto::Command = &chat.commands[i];
            CommandRow {
                name: command.name.as_str().into(),
                takes: command.takes.as_deref().unwrap_or_default().into(),
                about: command.about.as_str().into(),
            }
        };
        let rows: Vec<_> = suggested.1.iter().map(row).collect();
        window.set_suggestions(ModelRc::new(VecModel::from(rows)));
        chat.suggested = suggested;
    }

    /// What's typed once it's one of the suggested commands.
    fn complete(&mut self, index: i32) -> String {
        let window = self.window();
        let Some(chat) = &mut self.chat else {
            return String::new();
        };
        let (start, suggested) = std::mem::take(&mut chat.suggested);
        window.set_suggestions(ModelRc::default());
        let command = usize::try_from(index).ok().and_then(|i| suggested.get(i));
        match command {
            Some(&i) => format!("{start}{} ", chat.commands[i].name),
            None => start,
        }
    }

    fn welcome(
        &mut self,
        you: User,
        channels: Vec<Channel>,
        mut rooms: Rooms,
        icon: Option<PictureId>,
        commands: Vec<proto::Command>,
    ) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        let window = self.window();
        window.set_server(entry.address.as_str().into());
        window.set_me(you.name.as_str().into());
        window.set_password("".into());
        window.set_sign_up_password("".into());
        window.set_busy(false);
        // (It's known since before the password was sent.)
        let server = self.settings.server(&entry.address).ok().flatten();
        let server = server.map_or_else(String::new, |fingerprint| fingerprint.to_string());
        (self.settings.address, self.settings.name) = (entry.address, entry.name);
        self.save();
        for (who, person) in self.settings.people(&server) {
            rooms.silence(who, person.muted);
            self.command(Command::Level(who, person.level()));
        }

        let row = |channel: &Channel| ChannelRow {
            name: channel.name.as_str().into(),
            unread: false,
        };
        let channel_rows = Rc::new(channels.iter().map(row).collect::<VecModel<_>>());
        let message_rows = Rc::new(VecModel::default());
        window.set_rooms(rooms.rows());
        window.set_channels(ModelRc::from(channel_rows.clone()));
        window.set_messages(ModelRc::from(message_rows.clone()));
        self.chat = Some(Chat {
            server,
            me: you,
            icon,
            commands,
            suggested: Default::default(),
            pictures: self.pictures.clone(),
            rooms,
            channels,
            logs: HashMap::new(),
            current: 0,
            channel_rows,
            message_rows,
        });
        window.set_page(Page::Chat);
        self.show_pictures();
        self.pick(0);
    }

    /// Shows one of the channels.
    fn pick(&mut self, channel: usize) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        if channel >= chat.channels.len() {
            return;
        }
        chat.current = channel;
        chat.log().unread = false;
        chat.mark(channel);
        window.set_current(channel as i32);
        chat.show_all(&window);
        window.invoke_show_newest();
        if !chat.log().is_loaded() {
            self.load();
        }
    }

    /// Asks for the channel's newest messages, or the next older ones.
    fn load(&mut self) {
        let Some(chat) = &mut self.chat else { return };
        let Some(channel) = chat.shown() else { return };
        if let Some(before) = chat.log().ask() {
            self.command(Command::Tell(ToServer::History { channel, before }));
        }
    }

    /// Whether what was typed is on its way.
    fn post(&mut self, typed: &str) -> bool {
        let Some(channel) = self.chat.as_ref().and_then(Chat::shown) else {
            return false;
        };
        let posted = clean_body(typed);
        // Enter on nothing needs no lecture.
        let notice = match posted {
            Err(why) if !typed.trim().is_empty() => why.to_string(),
            _ => String::new(),
        };
        self.window().set_notice(notice.into());
        let Ok(body) = posted else { return false };
        self.command(Command::Tell(ToServer::Post { channel, body }));
        self.suggest("");
        true
    }

    fn voice_state(&self) -> VoiceState {
        VoiceState {
            muted: self.muted || self.deafened,
            deafened: self.deafened,
        }
    }

    fn join(&self, room: usize) {
        let Some(chat) = &self.chat else { return };
        let Some(channel) = chat.rooms.channel(room) else {
            return;
        };
        if chat.rooms.here().is_none_or(|here| here.id != channel) {
            let state = self.voice_state();
            self.command(Command::Tell(ToServer::Join { channel, state }));
        }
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
            self.command(Command::Tell(ToServer::SetVoiceState(state)));
        }
        self.update_stage();
    }

    fn set_audio(&self) {
        self.save();
        self.command(Command::Audio(self.settings.audio.clone()));
    }

    fn hear_chat(&mut self, message: ToClient) {
        let window = self.window();
        let Some(chat) = &mut self.chat else { return };
        match message {
            ToClient::Posted(message) => {
                let id = message.channel;
                let Some(channel) = chat.channels.iter().position(|c| c.id == id) else {
                    return;
                };
                let log = chat.logs.entry(id).or_default();
                let change = log.posted(message);
                if channel != chat.current {
                    log.unread = true;
                    chat.mark(channel);
                    return;
                }
                match change {
                    Change::None => {}
                    Change::Added => {
                        let row = log.last_row(&mut chat.pictures.borrow_mut());
                        chat.message_rows.extend(row);
                    }
                    Change::Changed => chat.show_all(&window),
                }
                window.invoke_follow();
            }
            ToClient::History {
                channel,
                messages,
                more,
            } => {
                let log = chat.logs.entry(channel).or_default();
                let (older, had) = (log.is_loaded(), log.len());
                log.loaded(messages, more);
                let added = log.len() - had;
                if chat.shown() != Some(channel) {
                    return;
                }
                if older {
                    chat.show_older(&window, added);
                } else {
                    chat.show_all(&window);
                    window.invoke_show_newest();
                }
            }
            ToClient::NotPosted { body, why, .. } => {
                window.set_notice(format!("Your message wasn't sent. {why}").into());
                if window.get_draft().is_empty() {
                    window.set_draft(body.into());
                }
            }
            ToClient::InVoice(member) => {
                chat.rooms.entered(member);
                chat.show_room(&window);
                self.check_person();
                self.update_stage();
            }
            ToClient::OutOfVoice(who) => {
                chat.rooms.left(who);
                chat.show_room(&window);
                self.check_person();
                self.update_stage();
            }
            ToClient::NotJoined(why) => {
                window.set_notice(format!("You can't join. {why}").into());
            }
            ToClient::Changed(user) => {
                chat.rooms.changed(&user);
                let current = chat.shown();
                let mut shown = false;
                for (channel, log) in &mut chat.logs {
                    shown |= log.changed(&user) && Some(*channel) == current;
                }
                if shown {
                    chat.refresh();
                }
                if user.id == chat.me.id {
                    chat.me = user;
                    self.show_pictures();
                }
            }
            ToClient::Picture { id, content } => {
                if chat.pictures.borrow_mut().arrived(id, content) {
                    chat.rooms.show();
                    chat.refresh();
                    self.show_pictures();
                }
            }
            ToClient::PictureRefused(why) => {
                window.set_notice(format!("Your picture wasn't changed. {why}").into());
            }
            // (The network's thread sees to who watches.)
            ToClient::Welcome { .. }
            | ToClient::Refused(_)
            | ToClient::Watched { .. }
            | ToClient::Unwatched(_) => {}
        }
    }
}

impl Chat {
    /// Shows which voice channel the user is in.
    fn show_room(&self, window: &AppWindow) {
        let here = self.rooms.here();
        if here.is_none() {
            window.set_trouble("".into());
        }
        window.set_room(here.map_or("", |c| c.name.as_str()).into());
    }

    /// The channel that shows, if there are any.
    fn shown(&self) -> Option<ChannelId> {
        Some(self.channels.get(self.current)?.id)
    }

    /// Its log.
    fn log(&mut self) -> &mut Log {
        let id = self.channels[self.current].id;
        self.logs.entry(id).or_default()
    }

    /// Shows whether a channel has something unread.
    fn mark(&self, channel: usize) {
        let Channel { id, name, .. } = &self.channels[channel];
        let row = ChannelRow {
            name: name.into(),
            unread: self.logs.get(id).is_some_and(|log| log.unread),
        };
        if self.channel_rows.row_data(channel).as_ref() != Some(&row) {
            self.channel_rows.set_row_data(channel, row);
        }
    }

    /// Shows the channel's messages anew.
    fn show_all(&mut self, window: &AppWindow) {
        let pictures = self.pictures.clone();
        let log = self.log();
        let rows = log.rows(&mut pictures.borrow_mut());
        window.set_loaded(log.is_loaded());
        window.set_more(log.has_more());
        self.message_rows.set_vec(rows);
    }

    /// Brings the messages that show up to date, where they changed.
    fn refresh(&mut self) {
        let (shown, pictures) = (self.message_rows.clone(), self.pictures.clone());
        let rows = self.log().rows(&mut pictures.borrow_mut());
        for (i, row) in rows.into_iter().enumerate() {
            match shown.row_data(i) {
                Some(before) if before == row => {}
                Some(_) => shown.set_row_data(i, row),
                None => shown.push(row),
            }
        }
    }

    /// Shows that many messages before the others, which stay where they are.
    fn show_older(&mut self, window: &AppWindow, added: usize) {
        let (shown, pictures) = (self.message_rows.clone(), self.pictures.clone());
        let log = self.log();
        let rows = log.rows(&mut pictures.borrow_mut());
        for (i, row) in rows.into_iter().take(added + 1).enumerate() {
            match i < added {
                true => shown.insert(i, row),
                // What was the first isn't anymore, so it may show differently.
                false => shown.set_row_data(i, row),
            }
        }
        window.set_more(log.has_more());
        window.invoke_keep_place(added as i32);
    }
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
        let commands = [command("play"), command("playnext"), command("pause"), command("skip")];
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
}
