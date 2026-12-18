//! The messages of a channel, and how they show.

use crate::{
    FileRow, MessageRow, ReactionRow,
    media::{self, Key, Media},
    pictures::{AUTHOR, CARD, Pictures, SMALL},
};
use jiff::{Timestamp, tz::TimeZone};
use koeyo_common::proto::{Message, MessageId, Reaction, Tone, User, UserId};
use slint::{Color, ModelRc, SharedString, StyledText, VecModel};
use std::collections::{BTreeMap, HashMap};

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

/// What rows are made with.
pub struct Shown<'a> {
    pub me: &'a User,
    /// Everyone's names, for who reacted.
    pub names: &'a HashMap<UserId, String>,
    pub pictures: &'a mut Pictures,
    pub media: &'a mut Media,
    /// Physical pixels to each logical one.
    pub scale: f32,
    /// Whether the theme is light, so names are darker.
    pub light: bool,
    /// Whether the user may delete anyone's messages.
    pub admin: bool,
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

    /// A message was removed. Whether it was here.
    pub fn deleted(&mut self, id: MessageId) -> bool {
        self.messages.remove(&id).is_some()
    }

    /// Someone reacted to a message. Whether it's here.
    pub fn reacted(&mut self, id: MessageId, reactions: Vec<Reaction>) -> bool {
        match self.messages.get_mut(&id) {
            Some(message) => {
                message.reactions = reactions;
                true
            }
            None => false,
        }
    }

    pub fn get(&self, id: MessageId) -> Option<&Message> {
        self.messages.get(&id)
    }

    /// One of the files that came with the messages.
    pub fn file(&self, id: koeyo_common::proto::FileId) -> Option<&koeyo_common::proto::File> {
        self.messages.values().flat_map(|m| &m.files).find(|f| f.id == id)
    }

    pub fn rows(&self, shown: &mut Shown) -> Vec<MessageRow> {
        let before = [None].into_iter().chain(self.messages.values().map(Some));
        let messages = self.messages.values().zip(before);
        messages.map(|(m, before)| row(m, before, shown)).collect()
    }

    /// The last of [`Log::rows`].
    pub fn last_row(&self, shown: &mut Shown) -> Option<MessageRow> {
        let mut newest = self.messages.values().rev();
        Some(row(newest.next()?, newest.next(), shown))
    }

    /// Someone's name or picture changed. Whether they posted any of these, or are in them.
    pub fn changed(&mut self, user: &User) -> bool {
        let mut changed = false;
        for message in self.messages.values_mut() {
            let mut take = |who: &mut User| {
                if who.id == user.id {
                    *who = user.clone();
                    changed = true;
                }
            };
            take(&mut message.author);
            if let Some(author) = message.reply.as_mut().and_then(|r| r.author.as_mut()) {
                take(author);
            }
            if let Some(asked) = &mut message.asked {
                take(&mut asked.by);
            }
        }
        changed
    }
}

fn row(message: &Message, before: Option<&Message>, shown: &mut Shown) -> MessageRow {
    let (day, time) = day_and_time(message.sent_ms);
    let new_day = before.is_none_or(|b| day_and_time(b.sent_ms).0 != day);
    let goes_on = before.is_some_and(|before| {
        before.author.id == message.author.id
            && message.sent_ms - before.sent_ms < GROUP_MS
            && message.reply.is_none()
            && message.asked.is_none()
            && before.card.is_none()
    });
    let first = new_day || !goes_on;
    let (initial, color) = looks(&message.author);
    let color = readable(color, shown.light);
    let picture = match first || message.reply.is_some() || message.asked.is_some() {
        true => shown.pictures.image(message.author.picture, AUTHOR),
        false => Default::default(),
    };
    let mine = message.author.id == shown.me.id;
    let reply = message.reply.as_ref();
    let replied = reply.and_then(|r| r.author.as_ref());
    let (reply_initial, reply_color) = replied.map(looks).unwrap_or_default();
    let asked = message.asked.as_ref();
    let (asked_initial, asked_color) = asked.map(|a| looks(&a.by)).unwrap_or_default();
    let card = message.card.as_ref();
    let lines = card.map(|c| c.lines.join("\n")).unwrap_or_default();
    MessageRow {
        id: message.id.0 as i32,
        author: message.author.name.as_str().into(),
        initial,
        color,
        picture,
        bot: message.author.bot,
        time: time.into(),
        day: if new_day { day.into() } else { "".into() },
        first,
        text: markdown(&message.body),
        has_text: !message.body.is_empty(),
        can_delete: mine || shown.admin,
        for_me: !mine
            && (replied.is_some_and(|r| r.id == shown.me.id)
                || mentions(&message.body, &shown.me.name)
                || asked.is_some_and(|a| a.by.id == shown.me.id) && card.is_some()),
        reply: reply.is_some(),
        reply_author: replied.map_or("", |r| r.name.as_str()).into(),
        reply_initial,
        reply_color: readable(reply_color, shown.light),
        reply_picture: shown.pictures.image(replied.and_then(|r| r.picture), SMALL),
        reply_text: reply.map_or_else(String::new, quote).into(),
        asked: asked.map_or("", |a| a.by.name.as_str()).into(),
        asked_command: asked.map_or("", |a| a.command.as_str()).into(),
        asked_initial,
        asked_color: readable(asked_color, shown.light),
        asked_picture: shown.pictures.image(asked.and_then(|a| a.by.picture), SMALL),
        card: card.is_some(),
        card_tone: card.map_or(0, |c| match c.tone {
            Tone::Plain => 0,
            Tone::Good => 1,
            Tone::Bad => 2,
        }),
        card_picture: shown.pictures.image(card.and_then(|c| c.picture), CARD),
        card_title: card.map_or("", |c| c.title.as_str()).into(),
        card_lines: markdown(&lines),
        card_has_lines: !lines.is_empty(),
        card_footer: card.map_or("", |c| c.footer.as_str()).into(),
        files: ModelRc::new(VecModel::from(
            message.files.iter().map(|f| file_row(f, shown)).collect::<Vec<_>>(),
        )),
        reactions: ModelRc::new(VecModel::from(
            message
                .reactions
                .iter()
                .map(|r| reaction_row(r, shown))
                .collect::<Vec<_>>(),
        )),
    }
}

/// What isn't Markdown, or has more of it than can be shown, shows as it is.
fn markdown(text: &str) -> StyledText {
    StyledText::from_markdown(text).unwrap_or_else(|_| StyledText::from_plain_text(text))
}

/// Whether a message names someone, as `@name`.
fn mentions(body: &str, name: &str) -> bool {
    let (body, name) = (body.to_lowercase(), format!("@{}", name.to_lowercase()));
    body.match_indices(&name).any(|(at, _)| {
        let after = body[at + name.len()..].chars().next();
        after.is_none_or(|c| !c.is_alphanumeric() && c != '_')
    })
}

fn file_row(file: &koeyo_common::proto::File, shown: &mut Shown) -> FileRow {
    let (image, slot, width, height) = match file.image {
        Some((w, h)) => {
            let (lw, lh) = media::shown_size(w, h, media::MOST_SHOWN);
            let physical = ((lw * shown.scale).round() as u32, (lh * shown.scale).round() as u32);
            let slot = shown.media.slot(Key::File(file.id), physical);
            (true, slot as i32, lw, lh)
        }
        None => (false, -1, 0.0, 0.0),
    };
    FileRow {
        id: file.id.0 as i32,
        name: file.name.as_str().into(),
        size: size(file.size).into(),
        image,
        slot,
        width,
        height,
    }
}

fn reaction_row(reaction: &Reaction, shown: &Shown) -> ReactionRow {
    let mine = reaction.by.contains(&shown.me.id);
    let name = |id: &UserId| match *id == shown.me.id {
        true => "You".to_owned(),
        false => shown.names.get(id).cloned().unwrap_or_else(|| "Someone".into()),
    };
    let names: Vec<String> = reaction.by.iter().take(3).map(name).collect();
    let others = reaction.by.len().saturating_sub(names.len());
    let who = match (names.as_slice(), others) {
        ([], _) => "Nobody".to_owned(),
        ([one], 0) => one.clone(),
        ([one, two], 0) => format!("{one} and {two}"),
        (some, 0) => format!("{} and {}", some[..some.len() - 1].join(", "), some[some.len() - 1]),
        (some, 1) => format!("{} and 1 other", some.join(", ")),
        (some, n) => format!("{} and {n} others", some.join(", ")),
    };
    ReactionRow {
        emoji: reaction.emoji.as_str().into(),
        count: reaction.by.len() as i32,
        mine,
        who: format!("{who} reacted with {}", reaction.emoji).into(),
    }
}

/// How large a file is, for people.
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} bytes"),
        1000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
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

/// What shows of the message that one answers: without the marks that make text look
/// different.
fn quote(reply: &koeyo_common::proto::Reply) -> String {
    if reply.author.is_none() {
        return "The message was deleted.".into();
    }
    let text: String = reply.snippet.chars().filter(|c| !matches!(c, '*' | '`' | '~')).collect();
    let words: Vec<_> = text.split_whitespace().collect();
    match words.is_empty() {
        true => "A file".into(),
        false => words.join(" "),
    }
}

/// Names are darker on light themes, to be read.
pub fn readable(color: Color, light: bool) -> Color {
    match light {
        true => color.darker(0.45),
        false => color,
    }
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
    use koeyo_common::proto::{ChannelId, Reply, Role};

    fn user(id: i64, name: &str) -> User {
        User {
            id: UserId(id),
            name: name.into(),
            picture: None,
            bot: false,
            role: Role::Member,
        }
    }

    fn message(id: i64, author: i64, sent_ms: i64) -> Message {
        Message {
            id: MessageId(id),
            channel: ChannelId(1),
            author: user(author, "zoë"),
            sent_ms,
            body: id.to_string(),
            reply: None,
            files: Vec::new(),
            reactions: Vec::new(),
            card: None,
            asked: None,
        }
    }

    fn rows(log: &Log, me: &User) -> Vec<MessageRow> {
        let (sender, _) = tokio::sync::mpsc::unbounded_channel();
        let mut media = Media::new(sender);
        let mut pictures = Pictures::new(None);
        let names = HashMap::from([(UserId(2), "max".to_owned())]);
        let mut shown = Shown {
            me,
            names: &names,
            pictures: &mut pictures,
            media: &mut media,
            scale: 1.0,
            light: false,
            admin: false,
        };
        log.rows(&mut shown)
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
        assert!(log.deleted(MessageId(2)));
        assert!(!log.deleted(MessageId(2)));
        assert_eq!(log.len(), 2);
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
        let me = user(1, "zoë");
        let rows = rows(&log, &me);
        let first: Vec<_> = rows.iter().map(|r| r.first).collect();
        assert_eq!(first, [true, false, true, true, true]);
        let days: Vec<_> = rows.iter().map(|r| !r.day.is_empty()).collect();
        assert_eq!(days, [true, false, false, false, true]);
        assert_eq!(
            (rows[0].initial.as_str(), rows[0].time.as_str()),
            ("Z", "12:00")
        );
        let deletable: Vec<_> = rows.iter().map(|r| r.can_delete).collect();
        assert_eq!(deletable, [true, true, false, false, false]);
    }

    #[test]
    fn replies_and_reactions_show() {
        let mut log = Log::default();
        let me = user(1, "zoë");
        log.posted(message(1, 1, 0));
        let mut answer = message(2, 2, 1000);
        answer.author = user(2, "max");
        answer.reply = Some(Reply {
            id: MessageId(1),
            author: Some(me.clone()),
            snippet: "1".into(),
        });
        answer.reactions = vec![Reaction {
            emoji: "👍".into(),
            by: vec![UserId(1), UserId(2)],
        }];
        log.posted(answer);
        let rows = rows(&log, &me);
        let row = &rows[1];
        assert!(row.reply && row.first && row.for_me);
        assert_eq!((row.reply_author.as_str(), row.reply_text.as_str()), ("zoë", "1"));
        let reaction = slint::Model::row_data(&row.reactions, 0).unwrap();
        assert_eq!((reaction.count, reaction.mine), (2, true));
        assert_eq!(reaction.who, "You and max reacted with 👍");
    }

    #[test]
    fn mentions_are_whole_names() {
        assert!(mentions("hi @Zoë!", "zoë"));
        assert!(mentions("@zoë", "zoë"));
        assert!(!mentions("hi @zoëy", "zoë"));
        assert!(!mentions("zoë", "zoë"));
        assert_eq!(size(999), "999 bytes");
        assert_eq!(size(25_000_000), "25.0 MB");
    }
}
