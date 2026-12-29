//! What others wrote while the user didn't look: how they hear of messages that name them, and what
//! they missed while they were away.

use super::{App, looks_at_chat, with_app};
use crate::{Hub, Prefs, chime::Chime, log, marks, popup::Popup, settings, stage::is_used};
use koeyo_common::{
    proto::*,
    time::{Duration, Instant},
};
use slint::ComponentHandle;
use std::collections::HashMap;
use tracing::warn;

/// Messages that come closer together than this are heard as one.
const APART: Duration = Duration::from_secs(1);

/// So many characters of what a message says pop up.
const LONGEST: usize = 200;

/// What pops up only for the user to see how that is, is in no channel.
const NOWHERE: ChannelId = ChannelId(0);

/// The user clicked what popped up: shows its channel. (On whatever thread hears of it.)
pub fn open(channel: ChannelId) {
    let opened = slint::invoke_from_event_loop(move || {
        let mut window = None;
        with_app(|app| window = Some(app.window()));
        let Some(window) = window else { return };
        // (What moves in the window may have something to say to the app, so that's free.)
        window.global::<Prefs>().invoke_bring_up();
        with_app(|app| app.open_channel(channel));
    });
    if let Err(e) = opened {
        warn!("can't show what popped up: {e}");
    }
}

/// koeyo quits: nothing would hear that something is clicked that popped up.
#[cfg(not(target_arch = "wasm32"))]
pub fn end() {
    with_app(|app| app.popups.end());
}

impl App {
    /// Shows a channel, with nothing in front of it.
    fn open_channel(&mut self, channel: ChannelId) {
        let window = self.window();
        let Some(chat) = &self.chat else { return };
        let channel = chat
            .layout
            .channel(channel)
            .filter(|c| c.kind != ChannelKind::Voice);
        let Some(channel) = channel.map(|c| c.id) else {
            return;
        };
        let prefs = window.global::<Prefs>();
        if prefs.get_shown() {
            prefs.invoke_close();
        }
        window.global::<Hub>().set_shown(false);
        self.close_person();
        self.close_setup();
        if window.get_full() {
            self.stage.toggle_full();
        }
        window.set_picker_shown(false);
        self.pick(channel);
        window.invoke_show_chat();
    }

    /// Nothing in the channel that shows is news anymore, if the user looks at it. Whether
    /// some of it called them.
    pub(super) fn see(&mut self) -> bool {
        let window = self.window();
        let Some(chat) = &mut self.chat else {
            return false;
        };
        let Some(channel) = chat.current.filter(|_| looks_at_chat(&window)) else {
            return false;
        };
        if let Some(message) = chat.logs.entry(channel).or_default().see() {
            self.popups.seen(channel, message);
            self.tell(ToServer::Seen { channel, message });
        }
        self.calls.remove(&channel).is_some()
    }

    /// The user has seen a channel up to this message, with another koeyo of theirs or because they
    /// wrote it. Whether that takes away the line above what was new.
    pub(super) fn has_seen(&mut self, channel: ChannelId, message: MessageId, wrote: bool) -> bool {
        let Some(chat) = &mut self.chat else {
            return false;
        };
        let log = chat.logs.entry(channel).or_default();
        let all = log.seen_to(message, chat.me.id);
        // (Where they look, it stays until they're done.)
        let settled = all && (wrote || chat.current != Some(channel)) && log.settle();
        if let Some(calls) = self.calls.get_mut(&channel) {
            calls.retain(|call| *call > message);
        }
        self.popups.seen(channel, message);
        self.show_places();
        settled
    }

    /// What came while the user wasn't connected, as far as they haven't seen it.
    pub(super) fn missed(&mut self, missed: Vec<Missed>) {
        let Some(chat) = &mut self.chat else { return };
        let names = chat.people.names();
        // (They may know of some from before the connection was lost, and have seen others.)
        let known = std::mem::take(&mut self.calls);
        let mut new = Vec::new();
        for Missed {
            channel,
            seen,
            calls,
        } in missed
        {
            let log = chat.logs.entry(channel).or_default();
            log.unseen(seen);
            log.unread = chat.current != Some(channel);
            for call in calls {
                if !log::calls(&call.body, call.author, &chat.me, &names) {
                    continue;
                }
                self.calls.entry(channel).or_default().insert(call.message);
                let known = known.get(&channel);
                if !known.is_some_and(|known| known.contains(&call.message)) {
                    new.push((channel, call));
                }
            }
        }
        new.sort_by_key(|(_, call)| call.message);
        self.announce(new, false);
        self.refresh();
        self.show_places();
    }

    /// A message that just came names the user, who doesn't look at it.
    pub(super) fn called(&mut self, channel: ChannelId, message: MessageId) {
        self.calls.entry(channel).or_default().insert(message);
        let log = self.chat.as_ref().and_then(|chat| chat.logs.get(&channel));
        let Some(message) = log.and_then(|log| log.get(message)) else {
            return;
        };
        let call = Call {
            message: message.id,
            author: message.author.id,
            body: message.body.clone(),
        };
        self.announce(vec![(channel, call)], true);
    }

    /// Tells the user that these name them, oldest first, unless they don't want to hear of it.
    fn announce(&mut self, mut calls: Vec<(ChannelId, Call)>, heard: bool) {
        let window = self.window();
        let Some(chat) = &self.chat else { return };
        calls.retain(|(channel, _)| !chat.muted.contains(channel));
        let popup = told(&calls, &chat.people.names(), |channel| {
            let channel = chat.layout.channel(channel);
            channel.map_or("", |c| c.name.as_str())
        });
        let Some(popup) = popup else { return };
        let (popups, chime) = {
            let chosen = &self.settings.preferences;
            (chosen.popups, chosen.call_chime)
        };
        // (Whoever watches the user's screen isn't to read it.)
        if popups && !is_used(&window) && !self.stage.shares_screen() {
            self.popups.show(popup);
        }
        let now = Instant::now();
        let just = |at: Instant| now.duration_since(at) < APART;
        if heard && chime && !self.called.is_some_and(just) {
            self.called = Some(now);
            self.chime(Chime::Called);
        }
    }

    /// Has the user see and hear how they're told, as they chose it.
    pub(super) fn try_call(&self) {
        let window = self.window();
        let prefs = window.global::<Prefs>();
        let chosen = &self.settings.preferences;
        let silent = match () {
            () if !chosen.call_chime => "",
            () if self.deafened => "There's no sound, as you're deafened.",
            () if settings::level(chosen.chimes) == 0.0 => {
                "There's no sound, as chimes are at 0 %: see Voice & Video."
            }
            () => "",
        };
        prefs.set_call_note(silent.into());
        prefs.set_call_wrong(!silent.is_empty());
        if chosen.call_chime {
            self.chime(Chime::Called);
        }
        if !chosen.popups {
            return;
        }
        let popup = Popup {
            channel: NOWHERE,
            message: MessageId(0),
            title: "koeyo".into(),
            text: "This is how it looks when a message mentions you.".into(),
        };
        let weak = window.as_weak();
        self.popups.attempt(popup, move |trouble| {
            let told = weak.upgrade_in_event_loop(move |window| {
                let prefs = window.global::<Prefs>();
                match trouble {
                    Some(trouble) => {
                        prefs.set_call_note(trouble.into());
                        prefs.set_call_wrong(true);
                    }
                    None if prefs.get_call_wrong() => {}
                    None => prefs.set_call_note(
                        "Nothing in the corner? Your system may be set not to disturb you.".into(),
                    ),
                }
            });
            if let Err(e) = told {
                warn!("can't say how a pop-up went: {e}");
            }
        });
    }

    /// The user left the server, where some may have called them.
    pub(super) fn forget_calls(&mut self) {
        self.calls.clear();
        self.popups.clear();
    }
}

/// What pops up for these messages, oldest first: what it says if it's one, or else how many there
/// are and where.
fn told<'a>(
    calls: &[(ChannelId, Call)],
    names: &HashMap<UserId, String>,
    name_of: impl Fn(ChannelId) -> &'a str,
) -> Option<Popup> {
    let (channel, last) = calls.last()?;
    let (title, text) = match calls {
        [_] => {
            let author = names.get(&last.author).map_or("Someone", String::as_str);
            let said = marks::told(&last.body);
            let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut text: String = said.chars().take(LONGEST).collect();
            if text.len() < said.len() {
                text.push('…');
            }
            (format!("{author} in #{}", name_of(*channel)), text)
        }
        _ => {
            let mut places: Vec<String> = Vec::new();
            for (channel, _) in calls {
                let place = format!("#{}", name_of(*channel));
                if !places.contains(&place) {
                    places.push(place);
                }
            }
            let places = match &places[..] {
                [one] => one.clone(),
                [others @ .., last] => format!("{} and {last}", others.join(", ")),
                [] => String::new(),
            };
            (
                format!("{} messages mention you", calls.len()),
                format!("In {places}."),
            )
        }
    };
    Some(Popup {
        channel: *channel,
        message: last.message,
        title,
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_says_what_it_says_and_more_say_where_they_are() {
        let names = HashMap::from([(UserId(2), "zoe".to_owned())]);
        let call = |channel, id, author, body: &str| {
            let call = Call {
                message: MessageId(id),
                author: UserId(author),
                body: body.to_owned(),
            };
            (ChannelId(channel), call)
        };
        let told = |calls: &[_]| {
            let popup = told(calls, &names, |channel| {
                ["", "general", "random", "music"][channel.0 as usize]
            });
            popup.map(|p| (p.channel.0, p.message.0, p.title, p.text))
        };
        let of = |channel, message, title: &str, text: &str| {
            Some((channel, message, title.to_owned(), text.to_owned()))
        };
        assert_eq!(told(&[]), None);
        let one = call(1, 5, 2, "**@max**, [look](https://example.org)\nat `this`");
        assert_eq!(
            told(std::slice::from_ref(&one)),
            of(1, 5, "zoe in #general", "@max, look at this")
        );
        let long = call(2, 6, 3, &format!("@max {}", "é".repeat(300)));
        let (_, _, title, text) = told(std::slice::from_ref(&long)).unwrap();
        assert_eq!(title, "Someone in #random");
        assert_eq!((text.chars().count(), text.ends_with("é…")), (201, true));
        let again = call(1, 7, 2, "@max");
        assert_eq!(
            told(&[one.clone(), again.clone()]),
            of(1, 7, "2 messages mention you", "In #general.")
        );
        let last = call(3, 8, 2, "@max");
        assert_eq!(
            told(&[one, long, again, last]),
            of(
                3,
                8,
                "4 messages mention you",
                "In #general, #random and #music."
            )
        );
    }
}
