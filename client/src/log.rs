//! The messages of a channel, and how they show.

use crate::{
    MessageRow,
    pictures::{AUTHOR, Pictures},
};
use jiff::{Timestamp, tz::TimeZone};
use koeyo_common::proto::{Message, MessageId, User};
use slint::{Color, SharedString, StyledText};
use std::collections::BTreeMap;

/// Messages of one author in a row go under one name, unless this long passes in between.
const GROUP_MS: i64 = 5 * 60 * 1000;

/// What authors are told apart by, besides their names.
const COLORS: [u32; 8] = [
    0x7c8cff, 0x4fc3a1, 0xf2a65a, 0xe77fb3, 0x5ab8f2, 0xb58cf0, 0xe5c454, 0xf07f73,
];

/// What's known of a channel's messages: the newest, without gaps, once it's loaded.
#[derive(Default)]
pub struct Log {
    messages: BTreeMap<MessageId, Message>,
    /// Whether the server has older ones; not known until it's loaded.
    more: Option<bool>,
    /// Whether the server was asked for some.
    asked: bool,
    pub unread: bool,
}

/// What changed for those who show the log.
#[derive(Debug, PartialEq)]
pub enum Change {
    None,
    /// A message came after all others.
    Added,
    /// Anything else.
    Changed,
}

impl Log {
    pub fn is_loaded(&self) -> bool {
        self.more.is_some()
    }

    pub fn has_more(&self) -> bool {
        self.more == Some(true)
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// What to ask the server for next: the messages before this one, or the newest if
    /// it's `None`. Nothing if there are no more, or they were asked for already.
    pub fn ask(&mut self) -> Option<Option<MessageId>> {
        if self.asked || self.more == Some(false) {
            return None;
        }
        self.asked = true;
        let oldest = self.messages.first_key_value().map(|(id, _)| *id);
        Some(oldest.filter(|_| self.is_loaded()))
    }

    /// The server answered: these are the messages asked for.
    pub fn loaded(&mut self, messages: Vec<Message>, more: bool) {
        self.messages
            .extend(messages.into_iter().map(|m| (m.id, m)));
        (self.more, self.asked) = (Some(more), false);
    }

    /// A message was posted.
    pub fn posted(&mut self, message: Message) -> Change {
        let newest = self.messages.last_key_value().map(|(id, _)| *id);
        let id = message.id;
        match self.messages.insert(id, message) {
            Some(_) => Change::None,
            // Two that were posted at once may come in the other order.
            None if newest.is_some_and(|newest| newest > id) => Change::Changed,
            None => Change::Added,
        }
    }

    pub fn rows(&self, pictures: &mut Pictures) -> Vec<MessageRow> {
        let before = [None].into_iter().chain(self.messages.values().map(Some));
        let messages = self.messages.values().zip(before);
        messages.map(|(m, before)| row(m, before, pictures)).collect()
    }

    /// The last of [`Log::rows`].
    pub fn last_row(&self, pictures: &mut Pictures) -> Option<MessageRow> {
        let mut newest = self.messages.values().rev();
        Some(row(newest.next()?, newest.next(), pictures))
    }

    /// Someone's name or picture changed. Whether they posted any of these.
    pub fn changed(&mut self, user: &User) -> bool {
        let theirs = self.messages.values_mut().filter(|m| m.author.id == user.id);
        theirs.map(|message| message.author = user.clone()).count() > 0
    }
}

fn row(message: &Message, before: Option<&Message>, pictures: &mut Pictures) -> MessageRow {
    let (day, time) = day_and_time(message.sent_ms);
    let new_day = before.is_none_or(|b| day_and_time(b.sent_ms).0 != day);
    let goes_on = before.is_some_and(|before| {
        before.author.id == message.author.id && message.sent_ms - before.sent_ms < GROUP_MS
    });
    let (initial, color) = looks(&message.author);
    let picture = match new_day || !goes_on {
        true => pictures.image(message.author.picture, AUTHOR),
        false => Default::default(),
    };
    MessageRow {
        author: message.author.name.as_str().into(),
        initial,
        color,
        picture,
        bot: message.author.bot,
        time: time.into(),
        day: if new_day { day.into() } else { "".into() },
        first: new_day || !goes_on,
        // What isn't Markdown, or has more of it than can be shown, shows as it is.
        text: StyledText::from_markdown(&message.body)
            .unwrap_or_else(|_| StyledText::from_plain_text(&message.body)),
    }
}

/// What stands for someone: an initial, and a color.
pub fn looks(user: &User) -> (SharedString, Color) {
    let first = user.name.chars().take(1);
    let initial: String = first.flat_map(char::to_uppercase).collect();
    let color = COLORS[user.id.0.unsigned_abs() as usize % COLORS.len()];
    (
        initial.into(),
        Color::from_argb_encoded(0xff00_0000 | color),
    )
}

/// Where the user is.
fn day_and_time(ms: i64) -> (String, String) {
    let Ok(timestamp) = Timestamp::from_millisecond(ms) else {
        return Default::default();
    };
    let here = timestamp.to_zoned_datetime(TimeZone::system());
    (
        here.strftime("%A, %B %-d, %Y").to_string(),
        here.strftime("%H:%M").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use koeyo_common::proto::{ChannelId, UserId};

    fn message(id: i64, author: i64, sent_ms: i64) -> Message {
        Message {
            id: MessageId(id),
            channel: ChannelId(1),
            author: User {
                id: UserId(author),
                name: "zoë".into(),
                picture: None,
                bot: false,
            },
            sent_ms,
            body: id.to_string(),
        }
    }

    #[test]
    fn pages_are_asked_for_once() {
        let mut log = Log::default();
        // One that came live doesn't stand for the page with the newest.
        assert_eq!(log.posted(message(9, 1, 0)), Change::Added);
        assert_eq!(log.ask(), Some(None));
        assert_eq!(log.ask(), None);
        log.loaded(vec![message(8, 1, 0), message(9, 1, 0)], true);
        assert_eq!(log.len(), 2);
        assert_eq!(log.ask(), Some(Some(MessageId(8))));
        log.loaded(vec![message(7, 1, 0)], false);
        assert_eq!(log.ask(), None);
        assert!(log.is_loaded() && !log.has_more());
    }

    #[test]
    fn messages_stay_in_order() {
        let mut log = Log::default();
        assert_eq!(log.posted(message(1, 1, 0)), Change::Added);
        assert_eq!(log.posted(message(3, 1, 0)), Change::Added);
        assert_eq!(log.posted(message(2, 1, 0)), Change::Changed);
        assert_eq!(log.posted(message(2, 1, 0)), Change::None);
        let ids: Vec<_> = log.messages.keys().map(|id| id.0).collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[test]
    fn rows_group_by_author_and_time() {
        // Noon here, so that a few minutes later is the same day.
        let noon = jiff::civil::date(2026, 12, 15).at(12, 0, 0, 0);
        let noon = noon.to_zoned_datetime(TimeZone::system()).unwrap();
        let noon = noon.timestamp().as_millisecond();
        let mut log = Log::default();
        for (id, author, sent) in [
            (1, 1, noon),
            (2, 1, noon + 1000),
            (3, 2, noon + 2000),
            (4, 2, noon + 2000 + GROUP_MS),
            (5, 2, noon + 48 * 60 * 60 * 1000),
        ] {
            log.posted(message(id, author, sent));
        }
        let mut pictures = Pictures::new(None);
        let rows = log.rows(&mut pictures);
        let first: Vec<_> = rows.iter().map(|r| r.first).collect();
        assert_eq!(first, [true, false, true, true, true]);
        let days: Vec<_> = rows.iter().map(|r| !r.day.is_empty()).collect();
        assert_eq!(days, [true, false, false, false, true]);
        assert_eq!(
            (rows[0].initial.as_str(), rows[0].time.as_str()),
            ("Z", "12:00")
        );
        assert_eq!(rows.last(), log.last_row(&mut pictures).as_ref());
    }
}
