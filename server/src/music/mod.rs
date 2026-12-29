//! The bot that plays music in voice channels, as it's told in text channels: `/play something`,
//! or `s.play something`. It's in the channel like anyone else, and posts what it has to say.

mod commands;
mod covers;
mod deck;
mod links;
mod local;
mod musiclink;
mod resample;
pub mod setup;
mod spotify;
mod tape;
pub mod web;

pub use covers::Covers;
pub use local::Local;
pub use spotify::Spotify;
pub use tape::{RATE, Sample, Tape};

use crate::Shared;
use commands::Verb;
use deck::{Deck, Event};
use koeyo_common::{
    proto::{
        self, Asked, Card, ChannelId, Control, MusicKind, PictureId, Queue, Role, SessionId,
        ToClient, Tone, User,
    },
    sound,
};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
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

/// How many the music channel shows.
const LISTED: usize = 50;

/// How long to wait for a cover to show.
const COVER_FOR: Duration = Duration::from_secs(3);

/// How long searching may take.
const SEARCH_FOR: Duration = Duration::from_secs(15);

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
    /// What the library knows its cover by.
    pub cover: Option<String>,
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

pub type Looking<'a, T> = Pin<Box<dyn Future<Output = Result<T, Sorry>> + Send + 'a>>;

/// Where songs come from.
pub trait Library: Send + Sync + 'static {
    fn find<'a>(&'a self, what: &'a str) -> Finding<'a>;

    /// Starts loading a song from so far into it, which plays from what's returned.
    fn load(&self, song: &Song, from: Duration) -> Tape;

    /// Songs, albums, playlists and artists for some words, with their covers kept there.
    fn search<'a>(
        &'a self,
        _words: &'a str,
        _covers: &'a Covers,
    ) -> Looking<'a, Vec<proto::Music>> {
        Box::pin(async { Err(Sorry("I can't search here.".into())) })
    }

    /// What an album or a playlist is, and its songs; or an artist, and their albums.
    fn browse<'a>(
        &'a self,
        _uri: &'a str,
        _covers: &'a Covers,
    ) -> Looking<'a, (proto::Music, Vec<proto::Music>)> {
        Box::pin(async { Err(Sorry("I can't show that here.".into())) })
    }

    /// Keeps a song's cover there.
    fn cover<'a>(&'a self, _song: &'a Song, _covers: &'a Covers) -> Looking<'a, PictureId> {
        Box::pin(async { Err(Sorry(String::new())) })
    }

    /// The name of a folder of songs, and theirs.
    fn list<'a>(&'a self, _folder: &'a str) -> Looking<'a, (String, Vec<String>)> {
        Box::pin(async { Err(Sorry("There are no songs on the server.".into())) })
    }
}

/// Pictures that `w` shows one of, at random.
#[derive(Clone)]
pub struct Pictures {
    /// What they're called.
    pub title: String,
    pub folder: std::path::PathBuf,
}

/// What the server knows of the bot.
pub(crate) struct Music {
    orders: UnboundedSender<Order>,
    /// Who it is, which the owner may change.
    me: Me,
    library: Arc<dyn Library>,
    /// Where admins set up what it plays music with.
    spotify: Option<Spotify>,
    covers: Arc<Covers>,
    /// What everyone was told it plays.
    queue: Arc<Mutex<Told>>,
    /// Where it's shown what to play.
    channel: ChannelId,
}

type Me = Arc<Mutex<User>>;

/// What everyone was told of the queue, and when: they go on counting by themselves.
struct Told {
    queue: Queue,
    at: Instant,
}

impl Told {
    fn new(queue: Queue) -> Self {
        let at = Instant::now();
        Self { queue, at }
    }

    /// What to tell those who come later: it's played further by then.
    fn now(&self) -> Queue {
        let mut queue = self.queue.clone();
        if let (Some(playing), false, false) = (&queue.playing, queue.paused, queue.loading) {
            let played = queue.played_ms + self.at.elapsed().as_millis() as u64;
            // (Not all files say how long they are.)
            queue.played_ms = match playing.length_ms {
                0 => played,
                length => played.min(length),
            };
        }
        queue
    }
}

struct Order {
    /// Who told it, and where.
    from: SessionId,
    channel: ChannelId,
    verb: Verb,
    args: String,
    /// An admin took it out of its voice channel: it leaves, wherever that admin is.
    disconnected: bool,
    /// Who asked for it, if anyone did.
    asked: Option<User>,
    /// Whether it's done without a word, unless it can't be.
    quiet: bool,
}

/// What the bot says: words, and how they're shown.
pub struct Said {
    pub text: String,
    pub card: Option<Card>,
    pub asked: Option<Asked>,
    /// Files that come with it: their names and what's in them.
    pub files: Vec<(String, Vec<u8>)>,
}

impl Music {
    /// Starts it, as `me`.
    pub(crate) fn start(
        shared: Weak<Shared>,
        me: User,
        bot: crate::Bot,
        covers: Arc<Covers>,
        channel: ChannelId,
    ) -> Self {
        let crate::Bot {
            library,
            spotify,
            pictures,
            ..
        } = bot;
        let me = Arc::new(Mutex::new(me));
        let queue = Arc::new(Mutex::new(Told::new(Queue::default())));
        let (orders, inbox) = mpsc::unbounded_channel();
        let (looks, finder) = mpsc::unbounded_channel::<Order>();
        let (found_tx, found) = mpsc::unbounded_channel();
        let (says, mouth) = mpsc::unbounded_channel();
        // One after another, so that songs are queued in the order they were asked for.
        let (finding, covering) = (library.clone(), covers.clone());
        let (missing, tells) = (spotify.clone(), shared.clone());
        tokio::spawn(async move {
            let mut finder = finder;
            while let Some(order) = finder.recv().await {
                let found = timeout(FIND_FOR, finding.find(&order.args)).await;
                let slow = || Err(Sorry("Spotify takes too long to answer.".into()));
                let found = found.unwrap_or_else(|_| slow());
                // An admin who wanted that may do something about it.
                let has = missing
                    .as_ref()
                    .map(Spotify::has)
                    .filter(|has| found.is_err() && !has.account);
                let admin = order
                    .asked
                    .as_ref()
                    .is_some_and(|by| by.role >= Role::Admin);
                if let (Some(has), true, Some(shared)) = (has, admin, tells.upgrade()) {
                    shared
                        .voice
                        .tell_newer(order.from, ToClient::MusicSetup { has, wanted: true });
                }
                // The first one's cover shows.
                let first = found.as_ref().ok().and_then(|found| found.songs.first());
                let cover = match first {
                    Some(song) => timeout(COVER_FOR, finding.cover(song, &covering))
                        .await
                        .ok()
                        .and_then(Result::ok),
                    None => None,
                };
                if found_tx.send((order, found, cover)).is_err() {
                    return;
                }
            }
        });
        tokio::spawn(speak(shared.clone(), me.clone(), mouth));
        if let Some(spotify) = &spotify {
            let (mut has, tells) = (spotify.0.has.subscribe(), shared.clone());
            tokio::spawn(async move {
                while has.changed().await.is_ok() {
                    let Some(shared) = tells.upgrade() else {
                        return;
                    };
                    let has = *has.borrow_and_update();
                    shared.tell_newer(&ToClient::MusicSetup { has, wanted: false });
                }
            });
        }
        let (covered, covers_in) = mpsc::unbounded_channel();
        let bot = Bot {
            shared,
            me: me.clone(),
            library: library.clone(),
            place: None,
            looks,
            says,
            asking: None,
            shown: None,
            covers: covers.clone(),
            known: HashMap::new(),
            covered,
            queue: queue.clone(),
            pictures,
        };
        tokio::spawn(bot.run(inbox, found, covers_in));
        Self {
            orders,
            me,
            library,
            spotify,
            covers,
            queue,
            channel,
        }
    }

    pub fn spotify(&self) -> Option<&Spotify> {
        self.spotify.as_ref()
    }

    /// What it plays.
    pub fn queue(&self) -> Queue {
        self.queue.lock().unwrap().now()
    }

    /// Looks for music.
    pub fn search(
        &self,
        words: String,
    ) -> impl Future<Output = Result<Vec<proto::Music>, String>> + Send + 'static {
        let (library, covers) = (self.library.clone(), self.covers.clone());
        async move { answer(timeout(SEARCH_FOR, library.search(&words, &covers)).await) }
    }

    /// What's in an album or a playlist, or an artist's albums.
    pub fn browse(
        &self,
        uri: String,
    ) -> impl Future<Output = Result<(proto::Music, Vec<proto::Music>), String>> + Send + 'static
    {
        let (library, covers) = (self.library.clone(), self.covers.clone());
        async move { answer(timeout(SEARCH_FOR, library.browse(&uri, &covers)).await) }
    }

    /// Plays something that the music channel shows, as if it was asked for there.
    pub fn enqueue(&self, from: SessionId, by: User, uri: &str, next: bool) {
        let verb = if next { Verb::PlayNext } else { Verb::Play };
        self.order(from, by, verb, uri);
    }

    /// Does what a button in the music channel says.
    pub fn control(&self, from: SessionId, by: User, control: Control) {
        let (verb, args) = match control {
            Control::Pause => (Verb::Pause, String::new()),
            Control::Resume => (Verb::Resume, String::new()),
            Control::Skip => (Verb::Skip, String::new()),
            Control::Shuffle => (Verb::Shuffle, String::new()),
            Control::Clear => (Verb::Clear, String::new()),
            Control::Remove(at) => (Verb::Remove, at.to_string()),
            Control::Leave => (Verb::Leave, String::new()),
            Control::Seek(ms) => (Verb::Seek, (f64::from(ms) / 1000.0).to_string()),
            Control::Move { from, to } => (Verb::Move, format!("{from} {to}")),
        };
        // (Clicked about in the bar, or dragged about in the queue, it says nothing of each time.)
        let quiet = matches!(control, Control::Seek(_) | Control::Move { .. });
        let _ = self.orders.send(Order {
            quiet,
            ..self.ordered(from, by, verb, &args)
        });
    }

    fn order(&self, from: SessionId, by: User, verb: Verb, args: &str) {
        let _ = self.orders.send(self.ordered(from, by, verb, args));
    }

    fn ordered(&self, from: SessionId, by: User, verb: Verb, args: &str) -> Order {
        Order {
            from,
            channel: self.channel,
            verb,
            args: args.to_owned(),
            disconnected: false,
            asked: Some(by),
            quiet: false,
        }
    }

    /// Its user, as it is now.
    pub fn me(&self) -> User {
        self.me.lock().unwrap().clone()
    }

    /// Someone changed, who may be the bot.
    pub fn changed(&self, user: &User) {
        let mut me = self.me.lock().unwrap();
        if me.id == user.id {
            *me = user.clone();
        }
    }

    /// Leaves its voice channel, if it's in one.
    pub fn disconnect(&self) {
        let _ = self.orders.send(Order {
            from: SessionId::default(),
            channel: ChannelId(0),
            verb: Verb::Leave,
            args: String::new(),
            disconnected: true,
            asked: None,
            quiet: false,
        });
    }

    /// Does what someone wrote, if it's a command: it isn't posted then, but answered.
    pub fn command(&self, from: SessionId, by: &User, channel: ChannelId, body: &str) -> bool {
        let Some((verb, args)) = commands::parse(body) else {
            return false;
        };
        let order = Order {
            from,
            channel,
            verb,
            args: args.to_owned(),
            disconnected: false,
            asked: Some(by.clone()),
            quiet: false,
        };
        let _ = self.orders.send(order);
        true
    }

    pub fn commands(&self) -> Vec<proto::Command> {
        commands::list()
    }
}

/// Posts what the bot says, in order.
async fn speak(shared: Weak<Shared>, me: Me, mut mouth: UnboundedReceiver<(ChannelId, Said)>) {
    while let Some((channel, said)) = mouth.recv().await {
        let Some(shared) = shared.upgrade() else {
            continue;
        };
        let me = me.lock().unwrap().clone();
        let text = said.text.clone();
        if let Err(why) = shared.post_as_bot(&me, channel, said).await {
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
    me: Me,
    library: Arc<dyn Library>,
    place: Option<Place>,
    looks: UnboundedSender<Order>,
    says: UnboundedSender<(ChannelId, Said)>,
    /// Who asked for what it does now.
    asking: Option<Asked>,
    /// What everyone was told of where it is, and what it plays.
    shown: Option<(ChannelId, Option<String>)>,
    covers: Arc<Covers>,
    /// Songs' covers, by the songs' ids, once they're kept (or can't be).
    known: HashMap<String, Option<PictureId>>,
    covered: UnboundedSender<(String, Option<PictureId>)>,
    /// What everyone was told of the queue.
    queue: Arc<Mutex<Told>>,
    pictures: Option<Pictures>,
}

impl Bot {
    async fn run(
        mut self,
        mut orders: UnboundedReceiver<Order>,
        mut found: UnboundedReceiver<(Order, Result<Found, Sorry>, Option<PictureId>)>,
        mut covered: UnboundedReceiver<(String, Option<PictureId>)>,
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
                Some((order, found, cover)) = found.recv() => {
                    self.asking = asked(&order);
                    self.found(order, found, cover);
                    self.asking = None;
                }
                Some((song, cover)) = covered.recv() => drop(self.known.insert(song, cover)),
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

    /// Says something, in a plain card.
    fn say(&self, channel: ChannelId, text: impl Into<String>) {
        let text = text.into();
        let lines = text.lines().map(str::to_owned).collect();
        let card = Card {
            lines,
            ..Card::default()
        };
        self.say_card(channel, text, card);
    }

    /// Says that something can't be done.
    fn sorry(&self, channel: ChannelId, text: impl Into<String>) {
        let text = text.into();
        let card = Card {
            tone: Tone::Bad,
            lines: vec![text.clone()],
            ..Card::default()
        };
        self.say_card(channel, text, card);
    }

    fn say_card(&self, channel: ChannelId, text: String, card: Card) {
        let said = Said {
            text,
            card: Some(card),
            asked: self.asking.clone(),
            files: Vec::new(),
        };
        let _ = self.says.send((channel, said));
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
        self.asking = asked(&order);
        self.obey_now(order);
        self.asking = None;
    }

    fn obey_now(&mut self, mut order: Order) {
        if order.verb == Verb::Fortnite {
            (order.verb, order.args) = (Verb::Play, FORTNITE.into());
        }
        if order.disconnected {
            if let Some(place) = &mut self.place {
                place.deck.leave();
            }
            return;
        }
        let told = order.channel;
        let here = self.channel_of(order.from);
        let say = |text: &str| self.say(told, text);
        match order.verb {
            Verb::Help => say(&commands::help()),
            Verb::List if order.args.is_empty() => {
                self.sorry(told, "Name a folder: `/list <folder>`.")
            }
            Verb::List => {
                let (library, says, asked) =
                    (self.library.clone(), self.says.clone(), self.asking.clone());
                tokio::spawn(async move {
                    let (text, card) = match library.list(&order.args).await {
                        Ok((name, songs)) => listing(&name, &songs),
                        Err(Sorry(sorry)) => (
                            sorry.clone(),
                            Card {
                                tone: Tone::Bad,
                                lines: vec![sorry],
                                ..Card::default()
                            },
                        ),
                    };
                    let _ = says.send((
                        told,
                        Said {
                            text,
                            card: Some(card),
                            asked,
                            files: Vec::new(),
                        },
                    ));
                });
            }
            Verb::Picture => {
                let Some(pictures) = self.pictures.clone() else {
                    return self.sorry(told, "There are no pictures here.");
                };
                let (says, asked, title) = (
                    self.says.clone(),
                    self.asking.clone(),
                    pictures.title.clone(),
                );
                tokio::spawn(async move {
                    let said =
                        match tokio::task::spawn_blocking(move || pick_picture(&pictures)).await {
                            Ok(Some((number, name, content))) => {
                                let card = Card {
                                    title: title.clone(),
                                    footer: number,
                                    ..Card::default()
                                };
                                Said {
                                    text: title,
                                    card: Some(card),
                                    asked,
                                    files: vec![(name, content)],
                                }
                            }
                            _ => {
                                let sorry = "There are no pictures here.".to_owned();
                                let card = Card {
                                    tone: Tone::Bad,
                                    lines: vec![sorry.clone()],
                                    ..Card::default()
                                };
                                Said {
                                    text: sorry,
                                    card: Some(card),
                                    asked,
                                    files: Vec::new(),
                                }
                            }
                        };
                    let _ = says.send((told, said));
                });
            }
            Verb::Queue => {
                let (text, card) = self.queue();
                self.say_card(told, text, card);
            }
            Verb::Join => match here {
                None => self.sorry(
                    told,
                    "Join a voice channel first, for me to know where to go.",
                ),
                Some(channel) => {
                    if let Err(sorry) = self.go(channel, told) {
                        self.sorry(told, sorry);
                    }
                }
            },
            Verb::Play | Verb::PlayNext if order.args.is_empty() => {
                self.sorry(
                    told,
                    format!("What should I play? {}", commands::usage(order.verb)),
                );
            }
            Verb::Play | Verb::PlayNext => match here {
                None => self.sorry(
                    told,
                    "Join a voice channel first, for me to know where to play.",
                ),
                Some(channel) => {
                    let elsewhere = self.place.as_ref().map(|place| place.channel);
                    match elsewhere.filter(|&there| there != channel && self.is_anyone_in(there)) {
                        Some(_) => self.sorry(told, "I'm playing in another voice channel. Come over, or `/leave` me there."),
                        None => drop(self.looks.send(order)),
                    }
                }
            },
            _ => {
                let Some(place) = self.place.as_mut() else {
                    return self.sorry(told, "I'm not in a voice channel.");
                };
                if here != Some(place.channel) {
                    return self.sorry(told, "Join the voice channel that I'm in first.");
                }
                place.told = told;
                let deck = &mut place.deck;
                let said = match order.verb {
                    Verb::Leave => {
                        deck.leave();
                        return;
                    }
                    Verb::Skip => match deck.skip() {
                        Some(song) => {
                            let card = Card {
                                title: "Skipped".into(),
                                lines: vec![line(&song)],
                                ..Card::default()
                            };
                            return self.say_card(
                                told,
                                format!("Skipped {}.", describe(&song)),
                                card,
                            );
                        }
                        None => return self.sorry(told, "Nothing is playing."),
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
                    Verb::Seek => {
                        let Some(to) = commands::time(&order.args) else {
                            return self.sorry(told, commands::usage(Verb::Seek));
                        };
                        let Some(song) = deck.queue().next().cloned() else {
                            return self.sorry(told, "Nothing is playing.");
                        };
                        let by = order.asked.as_ref().map(|user| user.id);
                        if by.is_none() || deck.by() != by {
                            return self.sorry(
                                told,
                                "Only whoever queued this song can move about in it.",
                            );
                        }
                        if !song.length.is_zero() && to >= song.length {
                            return self
                                .sorry(told, format!("It's only {} long.", short(song.length)));
                        }
                        deck.seek(to);
                        if order.quiet {
                            return;
                        }
                        format!("Jumped to {} in {}.", short(to), describe(&song))
                    }
                    Verb::Remove => match order.args.parse::<usize>() {
                        Err(_) => commands::usage(Verb::Remove),
                        Ok(at) => match deck.remove(at) {
                            Some(song) if at == 0 => format!("Skipped {}.", describe(&song)),
                            Some(song) => format!("Removed {}.", describe(&song)),
                            None => "There's no song with that number.".into(),
                        },
                    },
                    Verb::Move => {
                        let places: Vec<_> = order
                            .args
                            .split_whitespace()
                            .map(str::parse::<usize>)
                            .collect();
                        let &[Ok(from), Ok(to)] = &places[..] else {
                            return self.sorry(told, commands::usage(Verb::Move));
                        };
                        match deck.rearrange(from, to) {
                            Some(_) if order.quiet => return,
                            Some(song) => format!("Moved {} to number {to}.", describe(&song)),
                            None => "There's no song with that number.".into(),
                        }
                    }
                    _ => unreachable!("handled above"),
                };
                self.say(told, said);
            }
        }
    }

    /// Songs were found for `play`.
    fn found(&mut self, order: Order, found: Result<Found, Sorry>, cover: Option<PictureId>) {
        let told = order.channel;
        let found = match found {
            Ok(found) => found,
            Err(Sorry(sorry)) => return self.sorry(told, sorry),
        };
        // It may have left meanwhile.
        let Some(channel) = self.channel_of(order.from) else {
            return self.sorry(
                told,
                "Join a voice channel first, for me to know where to play.",
            );
        };
        let place = match self.go(channel, told) {
            Ok(place) => place,
            Err(sorry) => return self.sorry(told, sorry),
        };
        let (count, first) = (found.songs.len(), found.songs[0].clone());
        let next = order.verb == Verb::PlayNext;
        let added = place
            .deck
            .add(found.songs, next, order.asked.as_ref().map(|user| user.id));
        let queued = place.deck.queue().count();
        let said = match (&found.title, added.at) {
            (None, 0) => format!("Playing {}.", describe(&first)),
            (None, 1) => format!("Up next: {}.", describe(&first)),
            (None, at) => format!("Queued {}: number {at}.", describe(&first)),
            (Some(title), 0) => format!("Playing {count} songs of **{}**.", plain(title)),
            (Some(title), 1) => format!("Up next: {count} songs of **{}**.", plain(title)),
            (Some(title), at) => {
                format!(
                    "Queued {count} songs of **{}**: number {at} on.",
                    plain(title)
                )
            }
        };
        let title = match (added.at, found.title.is_some()) {
            (0, _) => "Now Playing",
            (1, false) => "Up Next",
            (_, false) => "Added to Queue.",
            (_, true) => "Added to Queue.",
        };
        let mut lines = vec![line(&first)];
        if let Some(collection) = &found.title {
            lines = vec![
                format!("**{count} songs** from **{}**", plain(collection)),
                format!("Starting with {}", line(&first)),
            ];
        }
        let card = Card {
            tone: Tone::Good,
            picture: cover,
            title: title.into(),
            lines,
            footer: format!("Queue Length: {queued}"),
        };
        self.say_card(told, said, card);
    }

    /// What `queue` says, and shows.
    fn queue(&self) -> (String, Card) {
        let nothing = || {
            (
                "Nothing is queued.".to_owned(),
                Card {
                    title: "Nothing is queued.".into(),
                    ..Card::default()
                },
            )
        };
        let Some(place) = &self.place else {
            return nothing();
        };
        let mut songs = place.deck.queue();
        let Some(now) = songs.next() else {
            return nothing();
        };
        let paused = if place.deck.is_paused() {
            " (paused)"
        } else {
            ""
        };
        let mut card = Card {
            title: if paused.is_empty() {
                "Now Playing".into()
            } else {
                "Paused".into()
            },
            picture: self.known.get(&now.id).copied().flatten(),
            lines: vec![line(now)],
            ..Card::default()
        };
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
        if !next.is_empty() {
            card.lines.push(String::new());
            let numbered = next.iter().take(shown).enumerate();
            card.lines
                .extend(numbered.map(|(at, song)| format!("{}. {}", at + 1, line(song))));
        }
        let total: Duration = next.iter().map(|song| song.length).sum::<Duration>() + now.length;
        card.footer = format!("Queue Length: {} · {}", next.len() + 1, long(total));
        if next.len() > shown {
            card.footer
                .push_str(&format!(" · {} more not shown", next.len() - shown));
        }
        (text.trim_end().to_owned(), card)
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
                Event::Failed(song) => {
                    self.sorry(told, format!("I couldn't play {}.", describe(&song)))
                }
                Event::GaveUp => self.sorry(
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
        self.list();
        if now == self.shown {
            return;
        }
        if let Some(shared) = self.shared.upgrade() {
            let me = self.me.lock().unwrap().clone();
            shared.voice.set_bot(&shared, me, now.clone());
        }
        self.shown = now;
    }

    /// Tells everyone what's queued, if that changed.
    fn list(&mut self) {
        let place = self.place.as_ref();
        let mut songs = place.map(|place| place.deck.queue().take(LISTED + 1).collect::<Vec<_>>());
        let songs = songs.get_or_insert_default();
        for song in songs.iter() {
            if !self.known.contains_key(&song.id) {
                self.known.insert(song.id.clone(), None);
                let (library, covers, covered) = (
                    self.library.clone(),
                    self.covers.clone(),
                    self.covered.clone(),
                );
                let song = (*song).clone();
                tokio::spawn(async move {
                    if let Ok(Ok(cover)) = timeout(SEARCH_FOR, library.cover(&song, &covers)).await
                    {
                        let _ = covered.send((song.id, Some(cover)));
                    }
                });
            }
        }
        let music = |song: &&Song| listed(song, self.known.get(&song.id).copied().flatten());
        let mut listed = songs.iter().map(music);
        let deck = place.map(|place| &place.deck);
        let now = Queue {
            channel: place.map(|place| place.channel),
            playing: listed.next(),
            paused: deck.is_some_and(Deck::is_paused),
            played_ms: deck.map_or(0, |deck| deck.played().as_millis() as u64),
            loading: deck.is_some_and(Deck::is_loading),
            by: deck.and_then(Deck::by),
            next: listed.take(LISTED).collect(),
            more: deck.map_or(0, |deck| deck.queue().count().saturating_sub(LISTED + 1)),
        };
        let mut told = self.queue.lock().unwrap();
        // (How far it played changes all the time: clients go on counting. Not while it loads,
        // though: then it changes only as it's moved about in.)
        let played_ms = if now.loading {
            now.played_ms
        } else {
            told.queue.played_ms
        };
        let same = Queue {
            played_ms,
            ..now.clone()
        } == told.queue;
        if same {
            return;
        }
        *told = Told::new(now.clone());
        drop(told);
        if let Some(shared) = self.shared.upgrade() {
            shared.tell_everyone(&ToClient::Queue(now));
        }
    }
}

/// A song, as the music channel lists it.
fn listed(song: &Song, picture: Option<PictureId>) -> proto::Music {
    proto::Music {
        uri: song.id.clone(),
        kind: MusicKind::Song,
        title: song.title.clone(),
        about: song.artist.clone().unwrap_or_default(),
        length_ms: song.length.as_millis() as u64,
        picture,
    }
}

/// What's said of what was looked for.
fn answer<T>(found: Result<Result<T, Sorry>, tokio::time::error::Elapsed>) -> Result<T, String> {
    let found = found.unwrap_or_else(|_| Err(Sorry("Spotify takes too long to answer.".into())));
    found.map_err(|Sorry(why)| why)
}

/// What `fortnite` plays.
const FORTNITE: &str = "./fortnite-og-music.mp3";

/// What `list` says, and shows.
fn listing(name: &str, songs: &[String]) -> (String, Card) {
    let mut lines = Vec::new();
    let mut length = 0;
    for (at, song) in songs.iter().enumerate() {
        let line = if song.contains('`') {
            format!("`` {song} ``")
        } else {
            format!("`{song}`")
        };
        length += line.len() + 1;
        if length > 3500 {
            lines.push(format!("…and {} more.", songs.len() - at));
            break;
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push("It's empty.".into());
    }
    let text = format!("**{}**\n{}", plain(name), lines.join("\n"));
    (
        text,
        Card {
            title: name.to_owned(),
            lines,
            footer: format!("Songs: {}", songs.len()),
            ..Card::default()
        },
    )
}

/// One of the pictures, at random: its number, name and content.
fn pick_picture(pictures: &Pictures) -> Option<(String, String, Vec<u8>)> {
    let is_picture = |path: &std::path::Path| {
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_lowercase();
        path.is_file() && ["jpg", "jpeg", "png", "gif", "webp"].contains(&extension.as_str())
    };
    let mut all: Vec<_> = std::fs::read_dir(&pictures.folder)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_picture(p))
        .collect();
    all.sort();
    let at = rand::random_range(0..all.len().max(1));
    let path = all.get(at)?;
    let content = std::fs::read(path).ok()?;
    let name = path.file_name()?.to_str()?.to_owned();
    Some(((at + 1).to_string(), name, content))
}

/// Who asked for what an order is.
fn asked(order: &Order) -> Option<Asked> {
    let by = order.asked.clone()?;
    Some(Asked {
        by,
        command: commands::name(order.verb).into(),
    })
}

/// A song, as a card shows it: "[Afterlife ◦ Alex G · 3m 30s](link)", all of it a link like
/// Discord's bots have it. Without one, the title stands out.
fn line(song: &Song) -> String {
    let mut about = String::new();
    if let Some(artist) = &song.artist {
        about.push_str(&format!(" ◦ {}", plain(artist)));
    }
    if !song.length.is_zero() {
        about.push_str(&format!(" · {}", short(song.length)));
    }
    let title = plain(&song.title);
    match &song.link {
        Some(link) => format!("[{title}{about}]({link})"),
        None => format!("**{title}**{about}"),
    }
}

/// "3m 30s".
fn short(length: Duration) -> String {
    let seconds = length.as_secs();
    match seconds / 60 {
        0 => format!("{seconds}s"),
        minutes => format!("{minutes}m {}s", seconds % 60),
    }
}

/// "1h 2m", or "3m 30s".
fn long(length: Duration) -> String {
    let minutes = length.as_secs() / 60;
    match minutes / 60 {
        0 => short(length),
        hours => format!("{hours}h {}m", minutes % 60),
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
    fn who_comes_later_hears_how_far_it_is_by_then() {
        let song = proto::Music {
            uri: "x".into(),
            kind: MusicKind::Song,
            title: "x".into(),
            about: String::new(),
            length_ms: 9000,
            picture: None,
        };
        let queue = Queue {
            playing: Some(song),
            played_ms: 1000,
            ..Queue::default()
        };
        let later = |queue: Queue, seconds| {
            let at = Instant::now().checked_sub(Duration::from_secs(seconds));
            let told = Told {
                queue,
                at: at.expect("the computer runs for longer than that"),
            };
            told.now().played_ms
        };
        assert!((4000..5000).contains(&later(queue.clone(), 3)));
        assert_eq!(later(queue.clone(), 30), 9000);
        let paused = Queue {
            paused: true,
            ..queue
        };
        assert_eq!(later(paused, 3), 1000);
    }

    #[test]
    fn songs_are_named_as_they_are() {
        let song = Song {
            id: "x".into(),
            title: "*NSYNC_ [Live]".into(),
            artist: Some("A.B".into()),
            length: Duration::from_secs(225),
            link: Some("https://open.spotify.com/track/x".into()),
            cover: None,
        };
        assert_eq!(
            describe(&song),
            r"**[\*NSYNC\_ \[Live\]](https://open.spotify.com/track/x)** by A\.B (3:45)"
        );
    }
}
