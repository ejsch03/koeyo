//! The bot that plays music in voice channels, as it's told in text channels: `/play something`,
//! or `s.play something`. It's in the channel like anyone else, and posts what it has to say.

mod commands;
mod deck;
mod links;
mod musiclink;
mod resample;
mod spotify;
mod tape;

pub use spotify::Spotify;
pub use tape::{RATE, Sample, Tape};

use crate::Shared;
use commands::Verb;
use deck::{Deck, Event};
use koeyo_common::{
    proto::{self, ChannelId, Message, SessionId, User},
    sound,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    time::{Instant, sleep_until, timeout},
};

/// How often the bot looks around when it plays nothing: whether it's alone.
const LOOK: Duration = Duration::from_secs(1);

/// How long it stays in a channel without anyone else.
const ALONE_FOR: Duration = Duration::from_secs(10 * 60);

/// How long finding a song may take.
const FIND_FOR: Duration = Duration::from_secs(30);

/// How many songs `queue` shows.
const SHOWN: usize = 10;

/// A song that can be played.
#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    /// What the library knows it by.
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub length: Duration,
    /// Where it can be seen.
    pub link: Option<String>,
}

/// What was asked for.
pub struct Found {
    pub songs: Vec<Song>,
    /// The album's or the playlist's, if it's one.
    pub title: Option<String>,
}

/// Why something can't be played, as the one who asked for it is told.
#[derive(Debug)]
pub struct Sorry(pub String);

pub type Finding<'a> = Pin<Box<dyn Future<Output = Result<Found, Sorry>> + Send + 'a>>;

/// Where songs come from.
pub trait Library: Send + Sync + 'static {
    fn find<'a>(&'a self, what: &'a str) -> Finding<'a>;

    /// Starts loading a song, which plays from what's returned.
    fn load(&self, song: &Song) -> Tape;
}

/// What the server knows of the bot.
pub(crate) struct Music {
    orders: UnboundedSender<Order>,
}

struct Order {
    /// Who told it, and where.
    from: SessionId,
    channel: ChannelId,
    verb: Verb,
    args: String,
}

impl Music {
    /// Starts it, as `me`.
    pub(crate) fn start(shared: Weak<Shared>, me: User, library: Arc<dyn Library>) -> Self {
        let (orders, inbox) = mpsc::unbounded_channel();
        let (looks, finder) = mpsc::unbounded_channel::<Order>();
        let (found_tx, found) = mpsc::unbounded_channel();
        let (says, mouth) = mpsc::unbounded_channel();
        // One after another, so that songs are queued in the order they were asked for.
        let finding = library.clone();
        tokio::spawn(async move {
            let mut finder = finder;
            while let Some(order) = finder.recv().await {
                let found = timeout(FIND_FOR, finding.find(&order.args)).await;
                let slow = || Err(Sorry("Spotify takes too long to answer.".into()));
                if found_tx.send((order, found.unwrap_or_else(|_| slow()))).is_err() {
                    return;
                }
            }
        });
        tokio::spawn(speak(shared.clone(), me.clone(), mouth));
        let bot = Bot {
            shared,
            me,
            library,
            place: None,
            looks,
            says,
            shown: None,
        };
        tokio::spawn(bot.run(inbox, found));
        Self { orders }
    }

    /// Does what a message says, if it's for the bot.
    pub fn obey(&self, from: SessionId, message: &Message) {
        if message.author.bot {
            return;
        }
        if let Some((verb, args)) = commands::parse(&message.body) {
            let order = Order {
                from,
                channel: message.channel,
                verb,
                args: args.to_owned(),
            };
            let _ = self.orders.send(order);
        }
    }

    pub fn commands(&self) -> Vec<proto::Command> {
        commands::list()
    }
}

/// Posts what the bot says, in order.
async fn speak(shared: Weak<Shared>, me: User, mut mouth: UnboundedReceiver<(ChannelId, String)>) {
    while let Some((channel, text)) = mouth.recv().await {
        let Some(shared) = shared.upgrade() else {
            continue;
        };
        if let Err(why) = shared.post(&me, channel, &text).await {
            tracing::warn!("the bot can't say {text:?}: {why}");
        }
    }
}

/// Where the bot is.
struct Place {
    channel: ChannelId,
    /// Where it was told what to do last, to say there what goes wrong.
    told: ChannelId,
    deck: Deck,
    /// Since when nobody else is there.
    alone: Option<Instant>,
}

struct Bot {
    shared: Weak<Shared>,
    me: User,
    library: Arc<dyn Library>,
    place: Option<Place>,
    looks: UnboundedSender<Order>,
    says: UnboundedSender<(ChannelId, String)>,
    /// What everyone was told of where it is, and what it plays.
    shown: Option<(ChannelId, Option<String>)>,
}

impl Bot {
    async fn run(
        mut self,
        mut orders: UnboundedReceiver<Order>,
        mut found: UnboundedReceiver<(Order, Result<Found, Sorry>)>,
    ) {
        let mut due = Instant::now();
        // It ends with the server, whose `Music` has the other end of `orders`. (The server may
        // not be there yet: this starts while it's made.)
        loop {
            let busy = self.place.as_ref().is_some_and(|place| {
                let heard = self.is_anyone_in(place.channel);
                place.deck.is_busy(heard)
            });
            let now = Instant::now();
            // (It doesn't make up for long breaks: the music took one.)
            if due + 10 * sound::FRAME_TIME < now {
                due = now;
            }
            let wake = if busy { due } else { now + LOOK };
            tokio::select! {
                order = orders.recv() => match order {
                    Some(order) => self.obey(order),
                    None => return,
                },
                Some((order, found)) = found.recv() => self.found(order, found),
                () = sleep_until(wake) => match busy {
                    true => {
                        self.frame();
                        due += sound::FRAME_TIME;
                    }
                    false => self.look_around(),
                },
            }
            self.show();
        }
    }

    fn say(&self, channel: ChannelId, text: impl Into<String>) {
        let _ = self.says.send((channel, text.into()));
    }

    /// The voice channel that whoever said something is in.
    fn channel_of(&self, who: SessionId) -> Option<ChannelId> {
        self.shared.upgrade()?.voice.channel_of(who)
    }

    fn is_anyone_in(&self, channel: ChannelId) -> bool {
        let shared = self.shared.upgrade();
        shared.is_some_and(|shared| shared.voice.is_anyone_in(channel))
    }

    /// Goes to a voice channel, unless it plays for others elsewhere.
    fn go(&mut self, channel: ChannelId, told: ChannelId) -> Result<&mut Place, &'static str> {
        let busy = |place: &Place| place.channel != channel && self.is_anyone_in(place.channel);
        if self.place.as_ref().is_some_and(busy) {
            return Err("I'm playing in another voice channel. Come over, or `/leave` me there.");
        }
        let place = self.place.get_or_insert_with(|| Place {
            channel,
            told,
            deck: Deck::new(),
            alone: None,
        });
        (place.channel, place.told, place.alone) = (channel, told, None);
        Ok(place)
    }

    fn obey(&mut self, order: Order) {
        let told = order.channel;
        let here = self.channel_of(order.from);
        let say = |text: &str| self.say(told, text);
        match order.verb {
            Verb::Help => say(&commands::help()),
            Verb::Queue => say(&self.queue()),
            Verb::Join => match here {
                None => say("Join a voice channel first, for me to know where to go."),
                Some(channel) => {
                    if let Err(sorry) = self.go(channel, told) {
                        self.say(told, sorry);
                    }
                }
            },
            Verb::Play | Verb::PlayNext if order.args.is_empty() => {
                say(&format!("What should I play? {}", commands::usage(order.verb)));
            }
            Verb::Play | Verb::PlayNext => match here {
                None => say("Join a voice channel first, for me to know where to play."),
                Some(channel) => {
                    let elsewhere = self.place.as_ref().map(|place| place.channel);
                    match elsewhere.filter(|&there| there != channel && self.is_anyone_in(there)) {
                        Some(_) => say("I'm playing in another voice channel. Come over, or `/leave` me there."),
                        None => drop(self.looks.send(order)),
                    }
                }
            },
            _ => {
                let Some(place) = self.place.as_mut() else {
                    return self.say(told, "I'm not in a voice channel.");
                };
                if here != Some(place.channel) {
                    return self.say(told, "Join the voice channel that I'm in first.");
                }
                place.told = told;
                let deck = &mut place.deck;
                let said = match order.verb {
                    Verb::Leave => {
                        deck.leave();
                        return;
                    }
                    Verb::Skip => match deck.skip() {
                        Some(song) => format!("Skipped {}.", describe(&song)),
                        None => "Nothing is playing.".into(),
                    },
                    Verb::Pause => match deck.pause() {
                        true => "Paused.".into(),
                        false => "Nothing is playing.".into(),
                    },
                    Verb::Resume => match deck.resume() && deck.playing().is_some() {
                        true => "Resumed.".into(),
                        false => "Nothing is paused.".into(),
                    },
                    Verb::Clear => match deck.clear() {
                        true => "Cleared the queue.".into(),
                        false => "There's no queue.".into(),
                    },
                    Verb::Shuffle => {
                        deck.shuffle();
                        "Shuffled the queue.".into()
                    }
                    Verb::Remove => match order.args.parse::<usize>() {
                        Err(_) => commands::usage(Verb::Remove),
                        Ok(at) => match deck.remove(at) {
                            Some(song) if at == 0 => format!("Skipped {}.", describe(&song)),
                            Some(song) => format!("Removed {}.", describe(&song)),
                            None => "There's no song with that number.".into(),
                        },
                    },
                    _ => unreachable!("handled above"),
                };
                self.say(told, said);
            }
        }
    }

    /// Songs were found for `play`.
    fn found(&mut self, order: Order, found: Result<Found, Sorry>) {
        let told = order.channel;
        let found = match found {
            Ok(found) => found,
            Err(Sorry(sorry)) => return self.say(told, sorry),
        };
        // It may have left meanwhile.
        let Some(channel) = self.channel_of(order.from) else {
            return self.say(told, "Join a voice channel first, for me to know where to play.");
        };
        let place = match self.go(channel, told) {
            Ok(place) => place,
            Err(sorry) => return self.say(told, sorry),
        };
        let (count, first) = (found.songs.len(), found.songs[0].clone());
        let next = order.verb == Verb::PlayNext;
        let added = place.deck.add(found.songs, next);
        let said = match (found.title, added.at) {
            (None, 0) => format!("Playing {}.", describe(&first)),
            (None, 1) => format!("Up next: {}.", describe(&first)),
            (None, at) => format!("Queued {}: number {at}.", describe(&first)),
            (Some(title), 0) => format!("Playing {count} songs of **{}**.", plain(&title)),
            (Some(title), 1) => format!("Up next: {count} songs of **{}**.", plain(&title)),
            (Some(title), at) => {
                format!("Queued {count} songs of **{}**: number {at} on.", plain(&title))
            }
        };
        self.say(told, said);
    }

    fn queue(&self) -> String {
        let Some(place) = &self.place else {
            return "Nothing is queued.".into();
        };
        let mut songs = place.deck.queue();
        let Some(now) = songs.next() else {
            return "Nothing is queued.".into();
        };
        let paused = if place.deck.is_paused() { " (paused)" } else { "" };
        let mut text = format!("Now: {}{paused}", describe(now));
        let next: Vec<_> = songs.collect();
        if !next.is_empty() {
            text.push_str("\n\n");
        }
        let mut shown = 0;
        for song in next.iter().take(SHOWN) {
            let line = format!("{}. {}\n", shown + 1, describe(song));
            // (With room for what's said after.)
            if text.chars().count() + line.chars().count() > proto::MAX_BODY - 100 {
                break;
            }
            text.push_str(&line);
            shown += 1;
        }
        if next.len() > shown {
            text.push_str(&format!("\n…and {} more.", next.len() - shown));
        }
        text.trim_end().to_owned()
    }

    /// Plays the next 10 ms.
    fn frame(&mut self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let Some(place) = &mut self.place else {
            return;
        };
        let heard = shared.voice.is_anyone_in(place.channel);
        let (packet, events) = place.deck.frame(&*self.library, heard);
        if let Some(packet) = packet {
            shared.voice.play(place.channel, &packet);
        }
        let told = place.told;
        for event in events {
            match event {
                Event::Failed(song) => self.say(told, format!("I couldn't play {}.", describe(&song))),
                Event::GaveUp => self.say(
                    told,
                    "Spotify doesn't give me anything to play right now. `/resume` tries again.",
                ),
                Event::Left => self.place = None,
            }
        }
    }

    /// Leaves once nobody's been with it for a while.
    fn look_around(&mut self) {
        let Some(place) = &self.place else {
            return;
        };
        let alone = !self.is_anyone_in(place.channel);
        let place = self.place.as_mut().expect("it's there");
        match (alone, place.alone) {
            (false, _) => place.alone = None,
            (true, None) => place.alone = Some(Instant::now()),
            (true, Some(since)) if since.elapsed() > ALONE_FOR => self.place = None,
            (true, Some(_)) => {}
        }
    }

    /// Tells everyone where it is, and what it plays, if that changed.
    fn show(&mut self) {
        let now = self.place.as_ref().map(|place| {
            let playing = place.deck.playing().map(|song| match &song.artist {
                Some(artist) => format!("{} · {artist}", song.title),
                None => song.title.clone(),
            });
            (place.channel, playing)
        });
        if now == self.shown {
            return;
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.voice.set_bot(&shared, self.me.clone(), now.clone());
        }
        self.shown = now;
    }
}

/// A song, as the bot names it.
fn describe(song: &Song) -> String {
    let title = plain(&song.title);
    let mut text = match &song.link {
        Some(link) => format!("**[{title}]({link})**"),
        None => format!("**{title}**"),
    };
    if let Some(artist) = &song.artist {
        text.push_str(&format!(" by {}", plain(artist)));
    }
    let seconds = song.length.as_secs();
    if seconds > 0 {
        text.push_str(&format!(" ({}:{:02})", seconds / 60, seconds % 60));
    }
    text
}

/// Text that's shown as it is, though it's taken for Markdown.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for c in text.chars().filter(|c| !c.is_control()) {
        if c.is_ascii_punctuation() {
            plain.push('\\');
        }
        plain.push(c);
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn songs_are_named_as_they_are() {
        let song = Song {
            id: "x".into(),
            title: "*NSYNC_ [Live]".into(),
            artist: Some("A.B".into()),
            length: Duration::from_secs(225),
            link: Some("https://open.spotify.com/track/x".into()),
        };
        assert_eq!(
            describe(&song),
            r"**[\*NSYNC\_ \[Live\]](https://open.spotify.com/track/x)** by A\.B (3:45)"
        );
    }
}
