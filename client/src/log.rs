//! The messages of a channel, and how they show.

use crate::{
    FileRow, MessageRow, ReactionRow, Span,
    app::film,
    links,
    marks::{self, Sayings, Shades},
    media::{self, Key, Media},
    pictures::{AUTHOR, CARD, Pictures, SMALL},
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use koeyo_common::proto::{Message, MessageId, Reaction, SNIPPET, Tone, User, UserId, snippet};
use slint::{Color, ModelRc, SharedString, VecModel};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::{
        Bound::{Excluded, Unbounded},
        Range,
    },
};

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
    /// Those that show that they were edited.
    edited: HashSet<MessageId>,
    /// Whether the server has older ones; not known until it's loaded.
    more: Option<bool>,
    /// Whether the server was asked for some.
    asked: bool,
    pub unread: bool,
    /// What others wrote after this one was new when the user came to look at it: there's a line
    /// above the first.
    line: Option<MessageId>,
    /// Whether some of it still is: they haven't looked.
    news: bool,
    /// The newest one that they've seen, as far as the server was told.
    seen: Option<MessageId>,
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
    pub sayings: &'a mut Sayings,
    /// Physical pixels to each logical one.
    pub scale: f32,
    /// How wide pictures can be, in logical pixels.
    pub room: f32,
    /// Whether the theme is light, so names are darker.
    pub light: bool,
    /// Whether the user may delete anyone's messages.
    pub admin: bool,
    /// The theme's accent, as `#rrggbb`, which names that are mentioned show in.
    pub accent: String,
    /// What day it is where the user is, for "Today" and "Yesterday".
    pub today: Date,
    /// Times are from 0:00 to 23:59.
    pub long_clock: bool,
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

    /// The user hasn't seen what came after this one. Whether the line is there from now on.
    pub fn unseen(&mut self, after: MessageId) -> bool {
        // (What they looked at before isn't new anymore, even if the line is still there.)
        !std::mem::replace(&mut self.news, true) && {
            self.line = Some(after);
            true
        }
    }

    /// The user looks at it: the newest message, if the server is to hear that they've seen it.
    pub fn see(&mut self) -> Option<MessageId> {
        // (Until it's loaded, they see nothing.)
        let newest = Some(*self.messages.last_key_value()?.0);
        if !self.is_loaded() {
            return None;
        }
        self.news = false;
        let before = self.seen;
        self.seen = before.max(newest);
        newest.filter(|_| newest > before)
    }

    /// The user has seen it up to this message, with another koeyo. Whether that's all there is.
    pub fn seen_to(&mut self, message: MessageId, me: UserId) -> bool {
        self.seen = self.seen.max(Some(message));
        let later = self.messages.range((Excluded(message), Unbounded));
        let all = later.into_iter().all(|(_, later)| later.author.id == me);
        if all {
            (self.unread, self.news) = (false, false);
        }
        all
    }

    /// The user looks at something else, or writes something here: what they've seen isn't new
    /// anymore. Whether there was a line.
    pub fn settle(&mut self) -> bool {
        !self.news && self.line.take().is_some()
    }

    /// The first message below the line.
    fn first_new(&self, me: UserId) -> Option<MessageId> {
        let mut later = self.messages.range((Excluded(self.line?), Unbounded));
        later.find(|(_, m)| m.author.id != me).map(|(id, _)| *id)
    }

    /// Someone changed what a message says. Whether it's here, or an answer to it.
    pub fn edited(&mut self, id: MessageId, body: &str, shows: bool) -> bool {
        let mut here = false;
        if let Some(message) = self.messages.get_mut(&id) {
            message.body = body.to_owned();
            here = true;
        }
        for reply in self
            .messages
            .values_mut()
            .filter_map(|m| m.reply.as_mut())
            .filter(|r| r.id == id)
        {
            reply.snippet = snippet(body);
            here = true;
        }
        if shows {
            self.edited.insert(id);
        }
        here
    }

    /// Those show that they were edited.
    pub fn were_edited(&mut self, messages: Vec<MessageId>) {
        self.edited.extend(messages);
    }

    /// The last message that someone wrote.
    pub fn last_of(&self, author: UserId) -> Option<&Message> {
        self.messages.values().rev().find(|m| m.author.id == author)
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
        self.messages
            .values()
            .flat_map(|m| &m.files)
            .find(|f| f.id == id)
    }

    pub fn rows(&self, shown: &mut Shown) -> Vec<MessageRow> {
        let before = [None].into_iter().chain(self.messages.values().map(Some));
        let messages = self.messages.values().zip(before);
        let rows = messages
            .map(|(m, before)| self.row(m, before, shown))
            .collect();
        shown.sayings.keep(|id| self.messages.contains_key(&id));
        rows
    }

    /// The last of [`Log::rows`].
    pub fn last_row(&self, shown: &mut Shown) -> Option<MessageRow> {
        let mut newest = self.messages.values().rev();
        Some(self.row(newest.next()?, newest.next(), shown))
    }

    fn row(&self, message: &Message, before: Option<&Message>, shown: &mut Shown) -> MessageRow {
        let fresh = self.first_new(shown.me.id) == Some(message.id);
        MessageRow {
            edited: self.edited.contains(&message.id),
            fresh,
            ..row(message, before.filter(|_| !fresh), before, shown)
        }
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

/// `above` is the one that it may go on from, and `before` the one before it.
fn row(
    message: &Message,
    above: Option<&Message>,
    before: Option<&Message>,
    shown: &mut Shown,
) -> MessageRow {
    let when = when(message.sent_ms, shown.today, shown.long_clock);
    let new_day = before.is_none_or(|b| self::when(b.sent_ms, shown.today, false).day != when.day);
    let goes_on = above.is_some_and(|before| {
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
    // (A card says it better, for those who can show one.)
    let shades = Shades {
        accent: shown.accent.clone(),
        light: shown.light,
    };
    let names = shown.names;
    let said = match card {
        Some(card) => {
            let lines = card.lines.join("\n");
            shown
                .sayings
                .show(message.id, &lines, |_| Vec::new(), &shades)
        }
        None => {
            let named = |text: &str| mentioned(text, names);
            shown
                .sayings
                .show(message.id, &message.body, named, &shades)
        }
    };
    MessageRow {
        edited: false,
        fresh: false,
        can_edit: mine && card.is_none(),
        id: message.id.0 as i32,
        author: message.author.name.as_str().into(),
        initial,
        color,
        picture,
        bot: message.author.bot,
        time: when.said.into(),
        clock: when.clock.into(),
        day: if new_day { when.day.into() } else { "".into() },
        first,
        said,
        has_text: !message.body.is_empty() && card.is_none(),
        can_delete: mine || shown.admin,
        for_me: !mine && replied.is_some_and(|r| r.id == shown.me.id)
            || calls(&message.body, message.author.id, shown.me, shown.names),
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
        asked_picture: shown
            .pictures
            .image(asked.and_then(|a| a.by.picture), SMALL),
        card: card.is_some(),
        card_tone: card.map_or(0, |c| match c.tone {
            Tone::Plain => 0,
            Tone::Good => 1,
            Tone::Bad => 2,
        }),
        card_picture: shown.pictures.image(card.and_then(|c| c.picture), CARD),
        card_title: card.map_or("", |c| c.title.as_str()).into(),
        card_footer: card.map_or("", |c| c.footer.as_str()).into(),
        // (What a card comes with is in it.)
        card_files: model(match card.is_some() {
            true => message.files.iter().map(|f| file_row(f, shown)).collect(),
            false => Vec::new(),
        }),
        files: model(match card.is_some() {
            true => Vec::new(),
            false => message.files.iter().map(|f| file_row(f, shown)).collect(),
        }),
        reactions: model(
            message
                .reactions
                .iter()
                .map(|r| reaction_row(r, shown))
                .collect(),
        ),
    }
}

/// (Nothing is the same as nothing, so that rows without any are the same too.)
fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    match rows.is_empty() {
        true => ModelRc::default(),
        false => ModelRc::new(VecModel::from(rows)),
    }
}

/// Where mentions are in what's being typed.
pub fn typed_spans(typed: &str, names: &HashMap<UserId, String>) -> Vec<Span> {
    let span = |at: Range<usize>| Span {
        from: at.start as i32,
        to: at.end as i32,
    };
    mentioned(typed, names).into_iter().map(span).collect()
}

/// Where a message has the `@name` of someone known, except in code and links.
fn mentioned(body: &str, names: &HashMap<UserId, String>) -> Vec<Range<usize>> {
    if !body.contains('@') {
        return Vec::new();
    }
    let mut names: Vec<&str> = names.values().map(String::as_str).collect();
    // The longest first: a name can start another.
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let links::Found {
        bare, marked, code, ..
    } = links::find(body);
    let (mut found, mut at, mut depth) = (Vec::new(), 0, 0);
    let mut before: Option<char> = None;
    while let Some(c) = body[at..].chars().next() {
        if let Some(code) = code.iter().find(|code| code.contains(&at)) {
            before = body[..code.end].chars().next_back();
            at = code.end;
            continue;
        }
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            // (Not in an address, nor in a link's.)
            '@' if depth <= 0 && may_mention(before) => {
                let after = &body[at + 1..];
                let named = names.iter().find(|name| {
                    let same = after
                        .get(..name.len())
                        .is_some_and(|it| it.eq_ignore_ascii_case(name));
                    same && after[name.len()..]
                        .chars()
                        .next()
                        .is_none_or(|n| !n.is_alphanumeric() && n != '_')
                });
                if let Some(name) = named {
                    let end = at + 1 + name.len();
                    found.push(at..end);
                    before = body[..end].chars().next_back();
                    at = end;
                    continue;
                }
            }
            _ => {}
        }
        before = Some(c);
        at += c.len_utf8();
    }
    let links = || marked.iter().chain(bare.iter().map(|(at, _)| at));
    found.retain(|at| !links().any(|link| link.contains(&at.start)));
    found
}

/// Whether an `@` after that character starts a mention: not in an address, nor in a link's.
fn may_mention(before: Option<char>) -> bool {
    before.is_none_or(|b| !b.is_alphanumeric() && !"/:._-".contains(b))
}

/// What's typed of a mention that ends at the cursor, and where its `@` is.
pub fn naming(typed: &str, cursor: usize) -> Option<(usize, &str)> {
    let (before, after) = typed.split_at_checked(cursor)?;
    // (In the middle of a word, it isn't known what's meant.)
    if after
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    let name = before
        .rsplit(|c: char| !c.is_alphanumeric() && !"._-".contains(c))
        .next()?;
    let start = before[..before.len() - name.len()].strip_suffix('@')?;
    let code = start.matches('`').count() % 2 == 1;
    (!code && may_mention(start.chars().next_back())).then_some((start.len(), name))
}

/// What's typed, and where the cursor is, once the mention from its `@` to the cursor is of
/// that name.
pub fn with_name(typed: &str, at: usize, cursor: usize, name: &str) -> Option<(String, usize)> {
    let (before, after) = (typed.get(..at)?, typed.get(cursor..)?);
    // A space after it, unless something else is there.
    let (space, after) = match after.strip_prefix(' ') {
        Some(after) => (" ", after),
        None if after.is_empty() => (" ", after),
        None => ("", after),
    };
    let start = format!("{before}@{name}{space}");
    Some((format!("{start}{after}"), start.len()))
}

/// Whether someone else's message names the user, as `@name`: where that stands out.
pub fn calls(body: &str, author: UserId, me: &User, names: &HashMap<UserId, String>) -> bool {
    if author == me.id || !body.contains('@') {
        return false;
    }
    let body = marks::tidy(body);
    let named = |at: Range<usize>| body[at.start + 1..at.end].eq_ignore_ascii_case(&me.name);
    mentioned(&body, names).into_iter().any(named)
}

fn file_row(file: &koeyo_common::proto::File, shown: &mut Shown) -> FileRow {
    let (image, slot, width, height) = match file.image {
        Some((w, h)) => {
            let (lw, lh) = media::shown_size(w, h, media::MOST_SHOWN);
            let scale = shown.scale * (shown.room / lw).min(1.0);
            let physical = ((lw * scale).round() as u32, (lh * scale).round() as u32);
            let slot = shown.media.slot(Key::File(file.id), physical);
            (true, slot as i32, lw, lh)
        }
        None => (false, -1, 0.0, 0.0),
    };
    FileRow {
        id: file.id.0 as i32,
        name: file.name.as_str().into(),
        size: size(file.size).into(),
        film: film::is_one(&file.name),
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
        false => shown
            .names
            .get(id)
            .cloned()
            .unwrap_or_else(|| "Someone".into()),
    };
    let names: Vec<String> = reaction.by.iter().take(3).map(name).collect();
    let others = reaction.by.len().saturating_sub(names.len());
    let who = match (names.as_slice(), others) {
        ([], _) => "Nobody".to_owned(),
        ([one], 0) => one.clone(),
        ([one, two], 0) => format!("{one} and {two}"),
        (some, 0) => format!(
            "{} and {}",
            some[..some.len() - 1].join(", "),
            some[some.len() - 1]
        ),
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
/// different, nor where links lead that show something else.
fn quote(reply: &koeyo_common::proto::Reply) -> String {
    if reply.author.is_none() {
        return "The message was deleted.".into();
    }
    let mut snippet = marks::told_short(&reply.snippet);
    // (It may have been cut off within a link.)
    if reply.snippet.chars().count() >= SNIPPET && snippet.contains("](") {
        snippet = marks::told(&format!("{})", reply.snippet))
            .trim_end_matches(')')
            .to_owned();
    }
    let text: String = snippet
        .chars()
        .filter(|c| !matches!(c, '*' | '`' | '~'))
        .collect();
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

/// When a message was sent, where the user is.
#[derive(Default)]
struct When {
    /// Between the messages of one day and the next'.
    day: String,
    /// Beside the author: "Today at 7:15 PM".
    said: String,
    /// Beside a message of the same author: "7:15 PM".
    clock: String,
}

/// What time it is then: "7:15 PM", or "19:15".
pub fn clock(at: &jiff::ZonedDateTime, long_clock: bool) -> String {
    let clock = at.strftime(match long_clock {
        true => "%-H:%M",
        false => "%-I:%M %p",
    });
    clock.to_string()
}

fn when(ms: i64, today: Date, long_clock: bool) -> When {
    let Ok(timestamp) = Timestamp::from_millisecond(ms) else {
        return When::default();
    };
    let here = timestamp.to_zoned_datetime(TimeZone::system());
    let clock = clock(&here, long_clock);
    let date = here.date();
    let said = match date {
        _ if date == today => format!("Today at {clock}"),
        _ if today.yesterday().is_ok_and(|yesterday| yesterday == date) => {
            format!("Yesterday at {clock}")
        }
        _ => format!("{} {clock}", here.strftime("%m/%d/%Y")),
    };
    When {
        day: here.strftime("%B %-d, %Y").to_string(),
        said,
        clock,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koeyo_common::proto::{Card, ChannelId, Reply, Role};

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
        let mut media = Media::new(sender, || ());
        let mut pictures = Pictures::new(None);
        let mut sayings = Sayings::new(crate::ink::Ink::new(|_, _| ()));
        let names = HashMap::from([(UserId(2), "max".to_owned())]);
        let mut shown = Shown {
            me,
            names: &names,
            pictures: &mut pictures,
            media: &mut media,
            sayings: &mut sayings,
            scale: 1.0,
            room: media::MOST_SHOWN.0,
            light: false,
            admin: false,
            accent: "#7c8cff".into(),
            today: jiff::civil::date(2026, 12, 15),
            long_clock: false,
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
        let said: Vec<_> = [0, 4]
            .map(|at| (rows[at].time.to_string(), rows[at].clock.to_string()))
            .into();
        assert_eq!(said[0], ("Today at 12:00 PM".into(), "12:00 PM".into()));
        assert_eq!(said[1].0, "12/17/2026 12:00 PM");
        assert_eq!(
            (rows[0].initial.as_str(), rows[0].day.as_str()),
            ("Z", "December 15, 2026")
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
        assert_eq!(
            (row.reply_author.as_str(), row.reply_text.as_str()),
            ("zoë", "1")
        );
        let reaction = slint::Model::row_data(&row.reactions, 0).unwrap();
        assert_eq!((reaction.count, reaction.mine), (2, true));
        assert_eq!(reaction.who, "You and max reacted with 👍");
    }

    #[test]
    fn the_bot_answers_with_its_card_alone() {
        let mut log = Log::default();
        let me = user(1, "zoë");
        let mut answer = message(1, 2, 0);
        answer.author = User {
            bot: true,
            ..user(2, "kun-bot")
        };
        answer.body = "Paused.".into();
        answer.card = Some(Card {
            lines: vec!["Paused.".into()],
            ..Card::default()
        });
        log.posted(answer);
        let row = &rows(&log, &me)[0];
        // (Its words stay in the message, for replies to it.)
        assert!(row.card && !row.has_text);
    }

    #[test]
    fn what_is_new_has_a_line_above() {
        let me = user(1, "zoë");
        let line = |log: &Log| {
            let rows = rows(log, &me);
            let mut fresh = rows.iter().filter(|row| row.fresh);
            let first = fresh.next().map(|row| {
                // (Whoever wrote it shows again.)
                assert!(row.first);
                row.id
            });
            assert!(fresh.next().is_none());
            first
        };
        let mut log = Log::default();
        // They were away since the third, which the user wrote like the fourth.
        assert!(log.unseen(MessageId(3)));
        assert_eq!(log.see(), None);
        let all = [(2, 2), (3, 1), (4, 1), (5, 2), (6, 2)];
        let all = all.map(|(id, author)| message(id, author, id * 1000));
        log.loaded(all.to_vec(), true);
        assert_eq!(line(&log), Some(5));
        // More that comes doesn't move it, until they've looked.
        log.posted(message(7, 2, 7000));
        assert!(!log.unseen(MessageId(6)));
        assert_eq!(line(&log), Some(5));
        assert!(!log.settle());
        assert_eq!((log.see(), log.see()), (Some(MessageId(7)), None));
        assert_eq!(line(&log), Some(5));
        // Without it, the next goes on from the one before.
        log.deleted(MessageId(5));
        assert_eq!(line(&log), Some(6));
        log.posted(message(8, 2, 8000));
        assert!(!rows(&log, &me).last().unwrap().first);
        assert!(log.unseen(MessageId(7)));
        assert_eq!(line(&log), Some(8));
        assert_eq!(log.see(), Some(MessageId(8)));
        assert!(log.settle() && !log.settle());
        assert_eq!(line(&log), None);
    }

    #[test]
    fn what_is_seen_elsewhere_is_seen() {
        let mut log = Log::default();
        for id in [4, 5] {
            log.posted(message(id, 2, 0));
        }
        log.posted(message(6, 1, 0));
        log.unread = log.unseen(MessageId(3));
        assert!(!log.seen_to(MessageId(4), UserId(1)));
        assert!(log.unread);
        // What they wrote themselves isn't news.
        assert!(log.seen_to(MessageId(5), UserId(1)));
        assert!(!log.unread && log.settle());
        log.loaded(Vec::new(), false);
        assert_eq!(log.see(), Some(MessageId(6)));
    }

    #[test]
    fn messages_call_whom_they_name() {
        let me = user(1, "zoë");
        let names = HashMap::from([(1, "zoë"), (2, "max"), (3, "zoë.b")]);
        let names = names
            .into_iter()
            .map(|(id, name)| (UserId(id), name.to_owned()));
        let names = names.collect();
        let is_called = |author, body: &str| {
            let mut message = message(1, author, 0);
            message.body = body.to_owned();
            calls(&message.body, message.author.id, &me, &names)
        };
        for body in ["hi @Zoë!", "@zoë", "@max and @zoë.", "**@zoë**: look"] {
            assert!(is_called(2, body), "{body}");
            // (Nobody calls themselves.)
            assert!(!is_called(1, body), "{body}");
        }
        for body in [
            "hi @zoëy",
            "zoë",
            "@max",
            "@zoë.b",
            "`@zoë`",
            "https://x.y/@zoë",
        ] {
            assert!(!is_called(2, body), "{body}");
        }
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(size(999), "999 bytes");
        assert_eq!(size(25_000_000), "25.0 MB");
    }

    #[test]
    fn names_are_completed_where_the_cursor_is() {
        for (typed, at, name) in [
            ("@", 0, ""),
            ("hi @Zo", 3, "Zo"),
            ("(@a.b-", 1, "a.b-"),
            ("é\n@ë", 3, "ë"),
            ("`x` @z", 4, "z"),
        ] {
            assert_eq!(naming(typed, typed.len()), Some((at, name)), "{typed}");
        }
        for nobody in [
            "",
            "hi",
            "me@zoe",
            "@zoe ",
            "@zoe,",
            "`@zoe",
            "```\n@zoe",
            "https://x.y/@zoe",
        ] {
            assert_eq!(naming(nobody, nobody.len()), None, "{nobody}");
        }
        // With more after the cursor; not within a word, nor within a character.
        assert_eq!(naming("hi @zo and max", 6), Some((3, "zo")));
        assert_eq!(naming("hi @zo and max", 5), None);
        assert_eq!(naming("@é", 2), None);
        assert_eq!(naming("@z", 9), None);

        let with = |typed, at, cursor| with_name(typed, at, cursor, "Zoë").unwrap();
        assert_eq!(with("hi @zo", 3, 6), ("hi @Zoë ".into(), 9));
        assert_eq!(with("hi @zo and max", 3, 6), ("hi @Zoë and max".into(), 9));
        assert_eq!(with("(@zo)", 1, 4), ("(@Zoë)".into(), 6));
        assert_eq!(with_name("é", 1, 1, "Zoë"), None);
    }

    #[test]
    fn mentioned_names_stand_out() {
        let names = HashMap::from([
            (UserId(1), "Zoe".to_owned()),
            (UserId(2), "Zoe.b".to_owned()),
        ]);
        let named = |body: &str| {
            let named = mentioned(body, &names).into_iter();
            named.map(|at| body[at].to_owned()).collect::<Vec<_>>()
        };
        for (body, expected) in [
            ("hi @zoe!", &["@zoe"][..]),
            ("@Zoe.b and @Zoe.", &["@Zoe.b", "@Zoe"]),
            ("**@Zoe** *hey @Zoe*, `code`", &["@Zoe", "@Zoe"]),
            ("[a @link](https://x.y/a) www.x.org @Zoe", &["@Zoe"]),
            ("it's `fine, @Zoe", &["@Zoe"]),
            ("```\n`@Zoe\n```\n@zoe", &["@zoe"]),
        ] {
            assert_eq!(named(body), expected, "{body}");
        }
        for nobody in [
            "mail me@zoe.com",
            "`@Zoe`",
            "[@Zoe](https://x.y/@Zoe)",
            "https://x.y/?u=@Zoe",
            "@Zoey",
            "@max",
            "no one",
        ] {
            assert_eq!(named(nobody), [""; 0], "{nobody}");
        }
        // In the message, too.
        let mut log = Log::default();
        let mut hello = message(1, 1, 0);
        hello.body = "# hi\n\n**@Max**, look".into();
        log.posted(hello);
        let row = &rows(&log, &user(1, "zoë"))[0];
        let block = slint::Model::row_data(&row.said, 1).unwrap();
        let names: Vec<_> = slint::Model::iter(&block.names).collect();
        assert_eq!(names, [Span { from: 0, to: 4 }]);
    }

    #[test]
    fn answers_show_what_links_show() {
        let quoted = |body: &str| {
            quote(&Reply {
                id: MessageId(1),
                author: Some(user(1, "zoë")),
                snippet: snippet(body),
            })
        };
        assert_eq!(quoted("**see** [the map](https://x.y/a)!"), "see the map!");
        assert_eq!(quoted("see https://x.y/a"), "see https://x.y/a");
        assert_eq!(quoted("# So:\n```rust\nlet a;\n```"), "So: let a;");
        assert_eq!(quoted("so:\n```rust\nlet a;\n"), "so: let a;");
        // Cut off, too.
        let long = format!("see [the map](https://x.y/{}) or not", "a".repeat(200));
        assert_eq!(quoted(&long), "see the map");
        let long = format!("(see) {}", "a".repeat(200));
        assert_eq!(quoted(&long), snippet(&long));
    }

    #[test]
    fn edited_messages_say_so() {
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
        log.posted(answer);
        assert!(log.edited(MessageId(1), "one", false));
        let shown = rows(&log, &me);
        assert!(shown[0].can_edit && !shown[0].edited && !shown[1].can_edit);
        assert_eq!(shown[1].reply_text, "one");
        assert!(log.edited(MessageId(1), "uno", true));
        assert!(rows(&log, &me)[0].edited);
        assert!(!log.edited(MessageId(9), "", true));
        assert_eq!(log.last_of(UserId(1)).map(|m| m.body.as_str()), Some("uno"));
    }

    #[test]
    fn times_say_how_long_ago() {
        let today = jiff::civil::date(2026, 12, 15);
        let shown = |day, hour, long_clock| {
            let then = jiff::civil::date(2026, 12, day).at(hour, 5, 0, 0);
            let then = then.to_zoned_datetime(TimeZone::system()).unwrap();
            when(then.timestamp().as_millisecond(), today, long_clock)
        };
        let at = |day, hour| shown(day, hour, false);
        assert_eq!(at(14, 19).said, "Yesterday at 7:05 PM");
        assert_eq!(at(15, 0).said, "Today at 12:05 AM");
        assert_eq!(at(3, 9).said, "12/03/2026 9:05 AM");
        assert_eq!(at(3, 9).day, "December 3, 2026");
        assert_eq!(shown(15, 19, true).said, "Today at 19:05");
        assert_eq!(shown(15, 0, true).clock, "0:05");
    }
}
