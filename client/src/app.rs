//! What happens when the user does something, or the server says something. All of it runs on
//! the window's thread.

use crate::{
    AppWindow, ChannelRow, MessageRow, Page,
    log::{Change, Log},
    net::{Command, Event, Login},
    settings::Settings,
};
use koeyo_common::{net::Fingerprint, proto::*};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::warn;

struct App {
    window: Weak<AppWindow>,
    commands: UnboundedSender<Command>,
    settings: Settings,
    /// Where the settings are kept, if they are.
    path: Option<PathBuf>,
    /// What the user logs in with, until that's done.
    entry: Option<Entry>,
    chat: Option<Chat>,
}

struct Entry {
    address: String,
    name: String,
    /// The server's, when the user is asked whether it's the right one.
    fingerprint: Option<Fingerprint>,
}

/// What the server told.
struct Chat {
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
    let app = Rc::new(RefCell::new(App {
        window: window.as_weak(),
        commands,
        settings,
        path,
        entry: None,
        chat: None,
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

    /// Goes back to the form, with `error` if it isn't empty.
    fn back(&mut self, error: &str) {
        (self.entry, self.chat) = (None, None);
        let window = self.window();
        window.set_page(Page::Form);
        window.set_busy(false);
        window.set_fingerprint("".into());
        window.set_notice("".into());
        window.set_draft("".into());
        window.set_error(error.into());
    }

    fn log_in(&mut self, register: bool) {
        let window = self.window();
        let address = window.get_address().trim().to_owned();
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
            Event::Heard(ToClient::Welcome { you, channels }) => self.welcome(&you, channels),
            Event::Heard(message) => self.hear_chat(message),
        }
    }

    fn welcome(&mut self, you: &User, channels: Vec<Channel>) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        let window = self.window();
        window.set_server(entry.address.as_str().into());
        window.set_me(you.name.as_str().into());
        window.set_password("".into());
        window.set_sign_up_password("".into());
        window.set_busy(false);
        (self.settings.address, self.settings.name) = (entry.address, entry.name);
        self.save();

        let row = |channel: &Channel| ChannelRow {
            name: channel.name.as_str().into(),
            unread: false,
        };
        let channel_rows = Rc::new(channels.iter().map(row).collect::<VecModel<_>>());
        let message_rows = Rc::new(VecModel::default());
        window.set_channels(ModelRc::from(channel_rows.clone()));
        window.set_messages(ModelRc::from(message_rows.clone()));
        self.chat = Some(Chat {
            channels,
            logs: HashMap::new(),
            current: 0,
            channel_rows,
            message_rows,
        });
        window.set_page(Page::Chat);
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
        true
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
                    Change::Added => chat.message_rows.extend(log.last_row()),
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
            ToClient::Welcome { .. } | ToClient::Refused(_) => {}
        }
    }
}

impl Chat {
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
        let Channel { id, name } = &self.channels[channel];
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
        let log = self.log();
        let rows: Vec<_> = log.rows().collect();
        window.set_loaded(log.is_loaded());
        window.set_more(log.has_more());
        self.message_rows.set_vec(rows);
    }

    /// Shows that many messages before the others, which stay where they are.
    fn show_older(&mut self, window: &AppWindow, added: usize) {
        let shown = self.message_rows.clone();
        let log = self.log();
        for (i, row) in log.rows().take(added + 1).enumerate() {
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
