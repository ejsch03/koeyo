//! Who's in which voice channel, and passing on what they say and share.

use crate::{
    News, Shared,
    music::Music,
    stream::{Allowance, Stream},
};
use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    input::MAX_INPUT,
    net::{self, Connection, set_video},
    proto::*,
    sound,
    video::{Missing, Report},
    voice::MAX_PACKET,
};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    future,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};
use tokio::sync::{broadcast, mpsc};

/// What a client may send per second, and at once, after it was held up:
/// - packets of voice: twice what talking takes,
const VOICE: (f32, f32) = (100.0, 50.0);
/// - bytes of what it shares: more than anyone's connection takes,
const SHARED: (f32, f32) = (50e6, 16e6);
/// - what it tells of what it watches, or shares,
const REPORTS: (f32, f32) = (1000.0, 500.0);
/// - and what its mouse and keyboard do: one that's told of a thousand times a second.
const INPUT: (f32, f32) = (2000.0, 500.0);

#[derive(Default)]
pub struct Voice(Mutex<Sessions>);

/// How the bot is known in voice channels. No client ever is.
const BOT: SessionId = SessionId(0);

/// Every client that's logged in, and where it is if it's in a voice channel.
#[derive(Default)]
struct Sessions {
    all: HashMap<SessionId, Client>,
    latest: SessionId,
    /// The bot, if it's in a voice channel.
    bot: Option<Member>,
    /// Since when there are people in each voice channel that has any. (The bot doesn't count.)
    active: HashMap<ChannelId, Instant>,
}

struct Client {
    user: User,
    place: Option<Place>,
    connection: Connection,
    mailbox: mpsc::UnboundedSender<ToClient>,
    /// It said so (see [`ToServer::CanControl`]).
    can_control: bool,
}

/// A client in a voice channel.
struct Place {
    /// It shares something if there's a [`Place::stream`].
    member: Member,
    connection: Connection,
    mailbox: mpsc::UnboundedSender<ToClient>,
    stream: Option<SharedStream>,
    /// Whose stream it watches.
    watches: Option<SessionId>,
}

type SharedStream = Arc<Mutex<Stream<Connection>>>;

/// One client's place here, which it gives up when this is dropped.
pub struct Seat<'a> {
    pub id: SessionId,
    connection: &'a Connection,
    /// What's for this client only.
    mailbox: mpsc::UnboundedSender<ToClient>,
    shared: &'a Shared,
}

/// What a client that takes a place gets to hear.
pub struct Ears {
    pub mail: mpsc::UnboundedReceiver<ToClient>,
    pub live: broadcast::Receiver<News>,
}

/// How it is in voice channels just when what's live begins for a client.
pub struct Now {
    pub in_voice: Vec<Member>,
    /// The users who are connected.
    pub online: HashSet<UserId>,
    pub active: Vec<(ChannelId, u64)>,
}

impl Voice {
    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        self.0.lock().unwrap()
    }

    /// Someone is as they are now from now on: everyone hears of it.
    pub fn changed(&self, shared: &Shared, user: &User) {
        let mut sessions = self.sessions();
        for client in sessions.all.values_mut() {
            if client.user.id == user.id {
                client.user = user.clone();
                if let Some(place) = &mut client.place {
                    place.member.user = user.clone();
                }
            }
        }
        if let Some(bot) = sessions.bot.as_mut().filter(|bot| bot.user.id == user.id) {
            bot.user = user.clone();
        }
        shared.tell_everyone(&ToClient::Changed(user.clone()));
    }

    /// Tells one client something that only newer ones understand, if it's one.
    pub fn tell_newer(&self, client: SessionId, message: ToClient) {
        if let Some(client) = self
            .sessions()
            .all
            .get(&client)
            .filter(|client| client.can_control)
        {
            // It's fine if it's just leaving.
            let _ = client.mailbox.send(message);
        }
    }

    /// Tells someone's other clients what one of them did, if they understand it: it's from
    /// [`MISSED`] on.
    fn tell_others_of(&self, user: UserId, but: SessionId, message: &ToClient) {
        for (id, client) in &self.sessions().all {
            if client.user.id == user && *id != but && net::minor(&client.connection) >= MISSED {
                let _ = client.mailbox.send(message.clone());
            }
        }
    }

    /// Someone isn't on the server anymore: all their clients leave, and are told why.
    pub fn remove(&self, shared: &Shared, user: UserId, why: &str) {
        self.remove_but(shared, user, None, why);
    }

    /// The same, but for one client of theirs, if that's to stay.
    pub fn remove_but(&self, shared: &Shared, user: UserId, stays: Option<SessionId>, why: &str) {
        let mut sessions = self.sessions();
        let theirs = sessions
            .all
            .iter()
            .filter(|(id, client)| client.user.id == user && Some(**id) != stays);
        let theirs: Vec<SessionId> = theirs.map(|(id, _)| *id).collect();
        for id in theirs {
            sessions.leave(shared, id);
            sessions.all[&id].connection.close(net::REMOVED, why);
        }
    }

    /// The server quits: all clients leave, and are told why.
    pub fn end(&self, why: &str) {
        for client in self.sessions().all.values() {
            client.connection.close(0, why);
        }
    }

    /// Takes everyone out of a voice channel, which is no more: the bot too.
    pub fn close(&self, shared: &Shared, channel: ChannelId) {
        let mut sessions = self.sessions();
        let there = sessions.places().map(|place| &place.member);
        let there: Vec<SessionId> = there
            .filter(|m| m.channel == channel)
            .map(|m| m.session)
            .collect();
        for who in there {
            sessions.leave(shared, who);
        }
        let bot_there = sessions
            .bot
            .as_ref()
            .is_some_and(|bot| bot.channel == channel);
        if let (true, Some(music)) = (bot_there, &shared.music) {
            music.disconnect();
        }
    }

    /// Takes someone out of their voice channel, if `by` may do that.
    pub fn disconnect(&self, shared: &Shared, by: &User, who: SessionId) -> Result<(), Refusal> {
        if by.role < Role::Admin {
            return Err(Refusal::NotAllowed);
        }
        let mut sessions = self.sessions();
        if who == BOT {
            let music = shared.music.as_ref().filter(|_| sessions.bot.is_some());
            return music.map(Music::disconnect).ok_or(Refusal::NotInVoice);
        }
        let client = sessions
            .all
            .get(&who)
            .filter(|client| client.place.is_some());
        let client = client.ok_or(Refusal::NotInVoice)?;
        if client.user.role == Role::Owner && by.role < Role::Owner {
            return Err(Refusal::NotAllowed);
        }
        if let Some(place) = sessions.leave(shared, who) {
            place.tell(ToClient::Disconnected { by: by.clone() });
        }
        Ok(())
    }

    /// The voice channel that a client is in, or if it isn't, its user with another.
    pub fn channel_of(&self, client: SessionId) -> Option<ChannelId> {
        let sessions = self.sessions();
        let user = sessions.all.get(&client)?.user.id;
        let place = sessions.place(client).or_else(|| {
            let mut others = sessions.places();
            others.find(|place| place.member.user.id == user)
        });
        place.map(|place| place.member.channel)
    }

    /// Puts the bot in a voice channel, where it plays this, or takes it out.
    pub fn set_bot(&self, shared: &Shared, bot: User, there: Option<(ChannelId, Option<String>)>) {
        let member = there.map(|(channel, playing)| Member {
            session: BOT,
            user: bot,
            channel,
            state: VoiceState {
                muted: false,
                deafened: true,
            },
            sharing: None,
            playing,
        });
        let mut sessions = self.sessions();
        if sessions.bot == member {
            return;
        }
        shared.tell_everyone(&match &member {
            Some(member) => ToClient::InVoice(member.clone()),
            None => ToClient::OutOfVoice(BOT),
        });
        sessions.bot = member;
    }

    /// Whether anyone is in a voice channel, besides the bot.
    pub fn is_anyone_in(&self, channel: ChannelId) -> bool {
        let sessions = self.sessions();
        sessions
            .places()
            .any(|place| place.member.channel == channel)
    }

    /// Sends the bot's music to all in a voice channel who hear.
    pub fn play(&self, channel: ChannelId, music: &sound::Packet) {
        let datagram = music.encode(Kind::Music, BOT);
        for place in self.sessions().places() {
            if place.member.channel == channel && !place.member.state.deafened {
                net::send_soon(&place.connection, datagram.clone());
            }
        }
    }
}

impl Sessions {
    /// Takes a client out of its voice channel, and tells everyone. Returns the place it had.
    fn leave(&mut self, shared: &Shared, id: SessionId) -> Option<Place> {
        let channel = self.place(id)?.member.channel;
        self.stop_sharing(id);
        self.unwatch(id);
        let place = self.all.get_mut(&id)?.place.take();
        shared.tell_everyone(&ToClient::OutOfVoice(id));
        self.recount(shared, channel);
        place
    }

    /// Takes note of whether people are in a channel, and tells everyone if that changed.
    fn recount(&mut self, shared: &Shared, channel: ChannelId) {
        let people = self.places().any(|place| place.member.channel == channel);
        let for_ms = match (people, self.active.contains_key(&channel)) {
            (true, false) => {
                self.active.insert(channel, Instant::now());
                Some(0)
            }
            (false, true) => {
                self.active.remove(&channel);
                None
            }
            _ => return,
        };
        shared.tell_everyone(&ToClient::Active { channel, for_ms });
    }

    fn places(&self) -> impl Iterator<Item = &Place> {
        self.all.values().filter_map(|client| client.place.as_ref())
    }

    fn place(&self, id: SessionId) -> Option<&Place> {
        self.all.get(&id)?.place.as_ref()
    }

    fn place_mut(&mut self, id: SessionId) -> Option<&mut Place> {
        self.all.get_mut(&id)?.place.as_mut()
    }

    /// What someone shares.
    fn stream(&self, id: SessionId) -> Option<SharedStream> {
        self.place(id)?.stream.clone()
    }

    /// Someone lets a viewer control what they share from now on, instead of whom they let
    /// before, or nobody. Both hear of it.
    fn lend(&self, sharer: SessionId, to: Option<(SessionId, Loan)>) {
        let Some(stream) = self.stream(sharer) else {
            return;
        };
        let before = stream.lock().unwrap().lend(to.map(|(viewer, _)| viewer));
        let ended = before.filter(|before| to.is_none_or(|(viewer, _)| viewer != *before));
        let ended = ended.map(|viewer| (viewer, None));
        let begins = to.map(|(viewer, loan)| (viewer, Some(loan)));
        for (viewer, loan) in ended.into_iter().chain(begins) {
            if let Some(place) = self.place(viewer) {
                place.tell(ToClient::Lent { sharer, loan });
            }
        }
    }

    /// A client shares nothing anymore. (Others hear of it some other way.)
    fn stop_sharing(&mut self, id: SessionId) {
        let Some(place) = self.place_mut(id) else {
            return;
        };
        place.member.sharing = None;
        let Some(stream) = place.stream.take() else {
            return;
        };
        place.make_room();
        let stream = stream.lock().unwrap();
        for (viewer, _) in stream.viewers() {
            if let Some(place) = self.place_mut(viewer) {
                place.watches = None;
                place.make_room();
            }
        }
    }

    /// Tells someone who shares how long packets may be to get to everyone who watches, if that's
    /// news. (As the sessions are locked, it hears of it before the next one watches.)
    fn tell_room(&self, sharer: SessionId, stream: &SharedStream) {
        let room = stream.lock().unwrap().take_new_room();
        if let (Some(room), Some(place)) = (room, self.place(sharer)) {
            place.tell(ToClient::Room(room));
        }
    }

    /// A client watches nothing anymore.
    fn unwatch(&mut self, id: SessionId) {
        let place = self.place_mut(id);
        let Some(sharer) = place.and_then(|place| place.watches.take()) else {
            return;
        };
        if let Some(place) = self.place(id) {
            place.make_room();
        }
        let Some(place) = self.place(sharer) else {
            return;
        };
        let stream = place.stream.as_ref();
        if stream.is_some_and(|stream| stream.lock().unwrap().unwatch(id)) {
            place.tell(ToClient::Unwatched(id));
        }
    }
}

impl Place {
    fn tell(&self, message: ToClient) {
        // It's fine if it's just leaving.
        let _ = self.mailbox.send(message);
    }

    /// Makes room for video, if there's any from or to this client.
    fn make_room(&self) {
        let video = self.stream.is_some() || self.watches.is_some();
        set_video(&self.connection, video);
    }
}

impl<'a> Seat<'a> {
    /// Tells this client's user's other clients what it did (see [`Voice::tell_others_of`]).
    pub fn tell_own(&self, message: &ToClient) {
        let user = self.user().id;
        self.shared.voice.tell_others_of(user, self.id, message);
    }

    /// Takes a place. The others in voice channels are as they were just when what's live
    /// begins. `None` if there are no more places.
    pub fn take(
        shared: &'a Shared,
        connection: &'a Connection,
        user: User,
    ) -> Option<(Self, Ears, Now)> {
        let mut sessions = shared.voice.sessions();
        // Not one that someone just had, who others may still hear.
        let after = |n| SessionId(sessions.latest.0.wrapping_add(n));
        let id = (1..=u16::MAX)
            .map(after)
            .find(|id| *id != BOT && !sessions.all.contains_key(id))?;
        sessions.latest = id;
        let first = !sessions
            .all
            .values()
            .any(|client| client.user.id == user.id);
        if first {
            let online = ToClient::Online {
                user: user.id,
                online: true,
            };
            shared.tell_everyone(&online);
        }
        let (mailbox, mail) = mpsc::unbounded_channel();
        let client = Client {
            user,
            place: None,
            connection: connection.clone(),
            mailbox: mailbox.clone(),
            can_control: false,
        };
        sessions.all.insert(id, client);
        let in_voice = sessions.places().map(|place| &place.member);
        let in_voice = in_voice.chain(&sessions.bot).cloned().collect();
        let online = sessions.all.values().map(|client| client.user.id).collect();
        let active = sessions.active.iter();
        let active = active.map(|(channel, since)| (*channel, since.elapsed().as_millis() as u64));
        let now = Now {
            in_voice,
            online,
            active: active.collect(),
        };
        let seat = Self {
            id,
            connection,
            mailbox,
            shared,
        };
        let live = shared.live.subscribe();
        Some((seat, Ears { mail, live }, now))
    }

    /// Who it is now.
    pub fn user(&self) -> User {
        self.shared.voice.sessions().all[&self.id].user.clone()
    }

    /// Enters a voice channel, from another one maybe.
    pub fn join(&self, channel: ChannelId, state: VoiceState) {
        let mut sessions = self.shared.voice.sessions();
        if let Some(place) = sessions.place_mut(self.id)
            && place.member.channel == channel
        {
            place.member.state = state;
            return self.tell_everyone(place);
        }
        let before = sessions.place(self.id).map(|place| place.member.channel);
        sessions.stop_sharing(self.id);
        sessions.unwatch(self.id);
        let Some(client) = sessions.all.get_mut(&self.id) else {
            return;
        };
        let place = Place {
            member: Member {
                session: self.id,
                user: client.user.clone(),
                channel,
                state,
                sharing: None,
                playing: None,
            },
            connection: self.connection.clone(),
            mailbox: self.mailbox.clone(),
            stream: None,
            watches: None,
        };
        self.tell_everyone(&place);
        client.place = Some(place);
        for channel in before.into_iter().chain([channel]) {
            sessions.recount(self.shared, channel);
        }
    }

    /// Others hear of it in the same order as it happens, as long as the sessions are locked.
    fn tell_everyone(&self, place: &Place) {
        let now = ToClient::InVoice(place.member.clone());
        self.shared.tell_everyone(&now);
    }

    pub fn set_state(&self, state: VoiceState) {
        let mut sessions = self.shared.voice.sessions();
        if let Some(place) = sessions.place_mut(self.id) {
            place.member.state = state;
            self.tell_everyone(place);
        }
    }

    pub fn leave(&self) {
        self.shared.voice.sessions().leave(self.shared, self.id);
    }

    /// What's for this client only.
    pub fn mailbox(&self) -> mpsc::UnboundedSender<ToClient> {
        self.mailbox.clone()
    }

    /// Takes someone else out of their voice channel, if this client's user may.
    pub fn disconnect(&self, who: SessionId) -> Result<(), Refusal> {
        let by = self.user();
        self.shared.voice.disconnect(self.shared, &by, who)
    }

    /// Shares something. Those who watch what it shared before go on with that, but whoever
    /// controlled that doesn't control this.
    pub fn share(&self, sharing: &Sharing) {
        let mut sessions = self.shared.voice.sessions();
        sessions.lend(self.id, None);
        let Some(place) = sessions.place_mut(self.id) else {
            return; // it isn't in a voice channel
        };
        place.member.sharing = Some(Sharing {
            title: clean_title(&sharing.title),
            ..*sharing
        });
        if place.stream.is_none() {
            let stream = Stream::new(self.id, self.connection.clone());
            place.stream = Some(Arc::new(Mutex::new(stream)));
            place.make_room();
        }
        self.tell_everyone(place);
    }

    pub fn stop_sharing(&self) {
        let mut sessions = self.shared.voice.sessions();
        if sessions.stream(self.id).is_none() {
            return;
        }
        sessions.stop_sharing(self.id);
        if let Some(place) = sessions.place(self.id) {
            self.tell_everyone(place);
        }
    }

    /// Watches what someone shares in the same channel.
    pub fn watch(&self, sharer: SessionId, wishes: Wishes) {
        let mut sessions = self.shared.voice.sessions();
        let channel = |id| sessions.place(id).map(|place| place.member.channel);
        let here = channel(self.id).is_some() && channel(self.id) == channel(sharer);
        let stream = sessions.stream(sharer);
        let Some(stream) = stream.filter(|_| here && sharer != self.id) else {
            return; // it just ended, which the client hears of
        };
        let watches = sessions.place(self.id).and_then(|place| place.watches);
        if watches != Some(sharer) {
            sessions.unwatch(self.id);
        }
        if let Some(place) = sessions.place_mut(self.id) {
            place.watches = Some(sharer);
            place.make_room();
        }
        let line = self.connection.clone();
        (stream.lock().unwrap()).watch(self.id, line, wishes.sound);
        sessions.tell_room(sharer, &stream);
        if let Some(place) = sessions.place(sharer) {
            let viewer = self.id;
            place.tell(ToClient::Watched { viewer, wishes });
        }
    }

    pub fn unwatch(&self) {
        self.shared.voice.sessions().unwatch(self.id);
    }

    /// Gives someone who watches what this client shares another rendition of it.
    pub fn give(&self, viewer: SessionId, rendition: u8) {
        let stream = self.shared.voice.sessions().stream(self.id);
        if let Some(stream) = stream {
            stream.lock().unwrap().give(viewer, rendition);
        }
    }

    /// The client understands what it takes to control what others share.
    pub fn can_control(&self) {
        if let Some(client) = self.shared.voice.sessions().all.get_mut(&self.id) {
            client.can_control = true;
        }
    }

    /// Lets someone who watches what this client shares control it, or nobody anymore.
    pub fn lend(&self, to: Option<(SessionId, Loan)>) -> Result<(), Refusal> {
        let sessions = self.shared.voice.sessions();
        if let Some((viewer, _)) = to {
            let watches = sessions.place(viewer).and_then(|place| place.watches);
            if watches != Some(self.id) {
                return Ok(()); // it just ended, which the client hears of
            }
            if !sessions.all[&viewer].can_control {
                return Err(Refusal::CannotControl);
            }
        }
        sessions.lend(self.id, to);
        Ok(())
    }

    /// Passes on what the client says and shares, as long as it's connected.
    pub async fn relay(&self) -> Infallible {
        let now = Instant::now();
        let allowance = |(per_second, at_once)| Allowance::new(per_second, at_once, now);
        let [mut voice, mut shared, mut reports, mut input] =
            [VOICE, SHARED, REPORTS, INPUT].map(allowance);
        while let Ok(datagram) = self.connection.read_datagram().await {
            let Some((kind, from, content)) = datagram::open(&datagram) else {
                continue;
            };
            let now = Instant::now();
            let allowed = match kind {
                Kind::Voice => datagram.len() <= MAX_PACKET && voice.take(1.0, now),
                Kind::Video | Kind::Tight | Kind::Sound | Kind::Clock => {
                    shared.take(datagram.len() as f32, now)
                }
                Kind::Report | Kind::Missing | Kind::Ping | Kind::Pointer => reports.take(1.0, now),
                Kind::Input => datagram.len() <= MAX_INPUT && input.take(1.0, now),
                Kind::Music => false,
            };
            // (Others believe who it's from.)
            if !allowed || from != self.id {
                continue;
            }
            match kind {
                Kind::Ping => net::send_soon(self.connection, datagram),
                _ => self.pass(kind, &datagram, content, now),
            }
        }
        future::pending().await
    }

    fn pass(&self, kind: Kind, datagram: &Bytes, content: Bytes, now: Instant) {
        let sessions = self.shared.voice.sessions();
        match kind {
            Kind::Voice => self.say(&sessions, datagram),
            Kind::Music | Kind::Ping => {}
            Kind::Video | Kind::Tight | Kind::Sound | Kind::Clock | Kind::Pointer => {
                let Some(stream) = sessions.stream(self.id) else {
                    return;
                };
                drop(sessions);
                let mut stream = stream.lock().unwrap();
                match kind {
                    Kind::Video | Kind::Tight => stream.video(kind, datagram, content, now),
                    Kind::Sound => stream.sound(datagram),
                    Kind::Pointer => stream.pointer(datagram),
                    _ => stream.clock(datagram),
                }
            }
            Kind::Report | Kind::Missing | Kind::Input => {
                let sharer = sessions.place(self.id).and_then(|place| place.watches);
                let Some(stream) = sharer.and_then(|sharer| sessions.stream(sharer)) else {
                    return;
                };
                drop(sessions);
                let watched = stream;
                let mut stream = watched.lock().unwrap();
                if kind == Kind::Input {
                    stream.input(self.id, datagram);
                } else if kind == Kind::Report {
                    let report = datagram::decode::<Report>(&content);
                    if let Some(report) = report.filter(|report| Some(report.to) == sharer) {
                        stream.report(self.id, datagram, &report);
                        if stream.has_new_room() {
                            // (Sessions are always locked first.)
                            drop(stream);
                            let sessions = self.shared.voice.sessions();
                            sessions.tell_room(report.to, &watched);
                        }
                    }
                } else {
                    let missing = datagram::decode::<Missing>(&content);
                    if let Some(missing) = missing.filter(|missing| Some(missing.of) == sharer) {
                        stream.missing(self.id, &missing, now);
                    }
                }
            }
        }
    }

    fn say(&self, sessions: &Sessions, datagram: &Bytes) {
        let Some(Place { member: me, .. }) = sessions.place(self.id) else {
            return;
        };
        if me.state.muted {
            return;
        }
        for place in sessions.places() {
            let other = &place.member;
            let hears = other.channel == me.channel && !other.state.deafened;
            if hears && other.session != self.id {
                net::send_soon(&place.connection, datagram.clone());
            }
        }
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.leave();
        let mut sessions = self.shared.voice.sessions();
        let Some(client) = sessions.all.remove(&self.id) else {
            return;
        };
        let user = client.user.id;
        if !sessions.all.values().any(|client| client.user.id == user) {
            let online = ToClient::Online {
                user,
                online: false,
            };
            self.shared.tell_everyone(&online);
        }
    }
}
