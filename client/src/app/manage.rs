//! What the owner and admins do with the server, and what the user does with others: the
//! person panel, the question in the middle of the window, the server panel.

use super::{
    App, Who,
    files::{self, Whose},
};
use crate::{
    AppWindow, Ask, Hub, PersonRow, Places, Theme,
    log,
    net::Command,
    pictures::PERSON,
    places,
    settings::{LOUDEST, Person as Sound},
    theme::{self, LOOKS},
};
use koeyo_common::proto::*;
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

/// What the question in the middle of the window is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    AddCategory,
    AddChannel {
        category: Option<CategoryId>,
        voice: bool,
    },
    RenameCategory(CategoryId),
    RenameChannel(ChannelId),
    RemoveCategory(CategoryId),
    RemoveChannel(ChannelId),
    Delete(MessageId),
    RenameBot(UserId),
}

/// What the question looks like.
struct Question<'a> {
    title: &'a str,
    about: &'a str,
    /// What's typed, at first, and what shows until something is: if anything is.
    field: Option<(&'a str, &'a str)>,
    confirm: &'a str,
    danger: bool,
}

pub fn wire(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let on = app.clone();
    window.global::<Ask>().on_done(move |text| on.borrow_mut().answered(&text));

    let hub = window.global::<Hub>();
    let on = app.clone();
    hub.on_choose_look(move |index| on.borrow_mut().choose_look(index));
    let on = app.clone();
    hub.on_rename(move |name| on.borrow().tell(ToServer::RenameServer(name.into())));
    let on = app.clone();
    hub.on_choose_icon(move || files::choose_picture(on.clone(), Whose::Server));
    let on = app.clone();
    hub.on_remove_icon(move || on.borrow().tell(ToServer::SetServerIcon(None)));
    let on = app.clone();
    hub.on_choose_bot_picture(move || files::choose_picture(on.clone(), Whose::Bot));
    let on = app.clone();
    hub.on_remove_bot_picture(move || on.borrow().tell(ToServer::SetBotPicture(None)));
    let on = app.clone();
    hub.on_rename_bot(move |name| on.borrow().rename_bot(&name));
    let on = app.clone();
    hub.on_log_out(move || on.borrow_mut().log_out());
}

impl App {
    /// Asks the user something, in the middle of the window.
    fn ask(&mut self, asked: Asked, question: &Question) {
        let window = self.window();
        let ask = window.global::<Ask>();
        let (text, placeholder) = question.field.unwrap_or_default();
        ask.set_title(question.title.into());
        ask.set_about(question.about.into());
        ask.set_field(question.field.is_some());
        ask.set_text(text.into());
        ask.set_placeholder(placeholder.into());
        ask.set_confirm(question.confirm.into());
        ask.set_danger(question.danger);
        ask.set_shown(true);
        self.asked = Some(asked);
    }

    /// The user answered what [`App::ask`] asked.
    fn answered(&mut self, text: &str) {
        let window = self.window();
        let ask = window.global::<Ask>();
        let Some(asked) = self.asked else {
            ask.set_shown(false);
            return;
        };
        let named = || clean_channel_name(text);
        let message = match asked {
            Asked::AddCategory => named().map(ToServer::AddCategory),
            Asked::AddChannel { category, voice } => named().map(|name| ToServer::AddChannel {
                name,
                kind: match voice {
                    true => ChannelKind::Voice,
                    false => ChannelKind::Text,
                },
                category,
            }),
            Asked::RenameCategory(id) => named().map(|name| ToServer::RenameCategory(id, name)),
            Asked::RenameChannel(id) => named().map(|name| ToServer::RenameChannel(id, name)),
            Asked::RemoveCategory(id) => Ok(ToServer::RemoveCategory(id)),
            Asked::RemoveChannel(id) => Ok(ToServer::RemoveChannel(id)),
            Asked::Delete(id) => Ok(ToServer::Delete(id)),
            Asked::RenameBot(bot) => {
                let name = text.trim();
                check_name(name).map(|()| ToServer::RenameBot { bot, name: name.to_owned() })
            }
        };
        match message {
            // It stays, to be typed again.
            Err(why) => ask.set_about(why.to_string().into()),
            Ok(message) => {
                self.asked = None;
                ask.set_shown(false);
                self.tell(message);
            }
        }
    }

    pub(super) fn ask_add_category(&mut self) {
        let question = Question {
            title: "Add a category",
            about: "Categories keep channels together.",
            field: Some(("", "New category")),
            confirm: "Add",
            danger: false,
        };
        self.ask(Asked::AddCategory, &question);
    }

    pub(super) fn ask_add_channel(&mut self, category: Option<CategoryId>, voice: bool) {
        let Some(chat) = &self.chat else { return };
        let within = category.and_then(|id| chat.layout.categories.iter().find(|c| c.id == id));
        let about = within.map_or_else(String::new, |c| format!("In {}.", c.name));
        let (title, placeholder) = match voice {
            true => ("Add a voice channel", "Lounge"),
            false => ("Add a text channel", "new-channel"),
        };
        let question = Question {
            title,
            about: &about,
            field: Some(("", placeholder)),
            confirm: "Add",
            danger: false,
        };
        self.ask(Asked::AddChannel { category, voice }, &question);
    }

    /// `kind` is what [`places`] calls a row.
    pub(super) fn ask_rename(&mut self, kind: i32, id: i64) {
        let Some(chat) = &self.chat else { return };
        let (asked, title, name) = match kind {
            places::CATEGORY => {
                let id = CategoryId(id);
                let Some(category) = chat.layout.categories.iter().find(|c| c.id == id) else {
                    return;
                };
                (Asked::RenameCategory(id), "Rename the category", category.name.clone())
            }
            _ => {
                let Some(channel) = chat.layout.channel(ChannelId(id)) else {
                    return;
                };
                (Asked::RenameChannel(channel.id), "Rename the channel", channel.name.clone())
            }
        };
        let question = Question {
            title,
            about: "",
            field: Some((&name, "")),
            confirm: "Save",
            danger: false,
        };
        self.ask(asked, &question);
    }

    pub(super) fn ask_remove(&mut self, kind: i32, id: i64) {
        let Some(chat) = &self.chat else { return };
        let (asked, title, about) = match kind {
            places::CATEGORY => {
                let id = CategoryId(id);
                let Some(category) = chat.layout.categories.iter().find(|c| c.id == id) else {
                    return;
                };
                let title = format!("Remove {}?", category.name);
                (Asked::RemoveCategory(id), title, "Its channels stay, without a category.")
            }
            _ => {
                let Some(channel) = chat.layout.channel(ChannelId(id)) else {
                    return;
                };
                let about = match channel.kind {
                    ChannelKind::Voice => "Whoever is in it leaves it.",
                    _ => "Its messages go with it, for good.",
                };
                (Asked::RemoveChannel(channel.id), format!("Delete {}?", channel.name), about)
            }
        };
        let question = Question {
            title: &title,
            about,
            field: None,
            confirm: "Delete",
            danger: true,
        };
        self.ask(asked, &question);
    }

    pub(super) fn ask_delete(&mut self, message: MessageId) {
        let question = Question {
            title: "Delete the message?",
            about: "Nobody sees it anymore once it's deleted.",
            field: None,
            confirm: "Delete",
            danger: true,
        };
        self.ask(Asked::Delete(message), &question);
    }

    /// Moves a category or a channel up or down by `by`.
    pub(super) fn move_place(&mut self, kind: i32, id: i64, by: i32) {
        let Some(chat) = &self.chat else { return };
        let message = match kind {
            places::CATEGORY => chat
                .layout
                .move_category(CategoryId(id), by)
                .map(ToServer::ArrangeCategories),
            _ => chat
                .layout
                .move_channel(ChannelId(id), by)
                .map(ToServer::ArrangeChannels),
        };
        if let Some(message) = message {
            self.tell(message);
        }
    }

    /// What an admin drags is over a row: where it would go shows.
    pub(super) fn aim(&mut self, index: i32, upper: bool) {
        let window = self.window();
        let rows = window.global::<Places>();
        let Some(chat) = &mut self.chat else { return };
        let dragged = places::Dragged {
            kind: rows.get_drag_kind(),
            id: rows.get_drag_id().into(),
        };
        let aim = usize::try_from(index).ok().and_then(|index| chat.layout.aim(dragged, index, upper));
        rows.set_line_at(aim.as_ref().map_or(-1, |aim| aim.line.0 as i32));
        rows.set_line_below(aim.as_ref().is_some_and(|aim| aim.line.1));
        chat.aim = aim.map(|aim| aim.order);
    }

    /// What was dragged is let go: it goes where it was over; unless the drag was cut short.
    pub(super) fn drop_dragged(&mut self, done: bool) {
        self.window().global::<Places>().set_line_at(-1);
        let Some(order) = self.chat.as_mut().and_then(|chat| chat.aim.take()) else {
            return;
        };
        if done {
            self.tell(order);
        }
    }

    pub(super) fn move_to(&mut self, channel: ChannelId, category: Option<CategoryId>) {
        let Some(chat) = &self.chat else { return };
        if let Some(order) = chat.layout.move_to(channel, category) {
            self.tell(ToServer::ArrangeChannels(order));
        }
    }

    fn choose_look(&mut self, index: i32) {
        let Some(look) = usize::try_from(index).ok().and_then(|i| LOOKS.get(i)) else {
            return;
        };
        self.settings.theme = look.id.into();
        self.save();
        theme::apply(&self.window(), look);
        // Names are darker on light themes.
        self.refresh();
        self.show_crowd();
        self.fill_person();
    }

    /// Shows someone: `right` if it's from the list on the right, `at` how far down.
    pub(super) fn show_person(&mut self, user: UserId, right: bool, at: f32) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        if user == chat.me.id {
            window.set_picture_shown(true);
            return;
        }
        let session = chat.rooms.session_of(user).map(|member| member.session);
        self.person = Some(Who { user, session });
        window.set_person_right(right);
        window.set_person_at(at);
        self.fill_person();
        window.set_person_shown(true);
    }

    /// Shows what's known of whom the person panel is about.
    pub(super) fn fill_person(&self) {
        let (Some(chat), Some(who)) = (&self.chat, self.person) else {
            return;
        };
        let member = || chat.rooms.session_of(who.user).map(|member| &member.user);
        let Some(user) = chat.people.get(who.user).map(|p| &p.user).or_else(member) else {
            return;
        };
        let window = self.window();
        let sound = self.settings.person(&chat.server, user.id, user.bot);
        let (initial, color) = log::looks(user);
        let light = window.global::<Theme>().get_light();
        let mine = chat.me.role;
        window.set_person(PersonRow {
            name: user.name.as_str().into(),
            initial,
            color: log::readable(color, light),
            picture: self.pictures.borrow_mut().image(user.picture, PERSON),
            role: match user.role {
                Role::Owner => "Owner",
                Role::Admin => "Admin",
                Role::Member => "",
            }
            .into(),
            bot: user.bot,
            heard: true,
            volume: sound.volume.min(LOUDEST) as i32,
            muted: sound.muted,
            can_disconnect: who.session.is_some()
                && mine >= Role::Admin
                && (user.role < Role::Owner || mine == Role::Owner),
            can_promote: mine == Role::Owner && !user.bot && user.role != Role::Owner,
            can_rename: mine == Role::Owner && user.bot,
            admin: user.role == Role::Admin,
        });
    }

    pub(super) fn close_person(&mut self) {
        if self.person.take().is_some() {
            self.window().set_person_shown(false);
        }
    }

    /// Changes how the one sounds whom the person panel is about.
    pub(super) fn change_person(&mut self, change: impl FnOnce(&mut Sound)) {
        let window = self.window();
        let (Some(chat), Some(who)) = (&mut self.chat, self.person) else {
            return;
        };
        let bot = chat.people.get(who.user).is_some_and(|p| p.user.bot);
        let mut sound = self.settings.person(&chat.server, who.user, bot);
        change(&mut sound);
        self.settings.set_person(&chat.server, who.user, bot, sound);
        chat.rooms.silence(who.user, sound.muted);
        window.set_person(PersonRow {
            volume: sound.volume as i32,
            muted: sound.muted,
            ..window.get_person()
        });
        self.command(Command::Level(who.user, sound.level()));
    }

    /// Whom the person panel is about may have come or gone.
    pub(super) fn check_person(&mut self) {
        let Some(who) = self.person else { return };
        let Some(chat) = &self.chat else {
            return self.close_person();
        };
        let session = chat.rooms.session_of(who.user).map(|member| member.session);
        if session != who.session {
            self.person = Some(Who { session, ..who });
            self.fill_person();
        }
    }

    pub(super) fn disconnect_person(&mut self) {
        let Some(chat) = &self.chat else { return };
        let member = self.person.and_then(|who| chat.rooms.session_of(who.user));
        if let Some(member) = member {
            self.tell(ToServer::Disconnect(member.session));
        }
        self.close_person();
    }

    /// The owner renames the music bot, in the server's settings.
    fn rename_bot(&self, typed: &str) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        let name = typed.trim();
        match (chat.people.bot(), check_name(name)) {
            (Some(bot), Ok(())) => self.tell(ToServer::RenameBot { bot: bot.id, name: name.to_owned() }),
            (_, Err(why)) => window.set_notice(why.to_string().into()),
            (None, _) => {}
        }
    }

    /// The owner renames the bot that the person panel is about.
    pub(super) fn ask_rename_person(&mut self) {
        let Some(chat) = &self.chat else { return };
        let Some(bot) = self.person.and_then(|who| chat.people.get(who.user)).map(|p| p.user.clone()) else {
            return;
        };
        if !bot.bot {
            return;
        }
        self.close_person();
        let title = format!("Rename {}", bot.name);
        let question = Question {
            title: &title,
            about: "Everyone sees it by that name, in its old messages too.",
            field: Some((&bot.name, "Its name")),
            confirm: "Rename",
            danger: false,
        };
        self.ask(Asked::RenameBot(bot.id), &question);
    }

    pub(super) fn set_person_admin(&mut self, admin: bool) {
        if let Some(who) = self.person {
            self.tell(ToServer::SetAdmin {
                user: who.user,
                admin,
            });
        }
    }
}
