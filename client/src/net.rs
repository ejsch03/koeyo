//! The connection to the server, on a thread of its own: the window tells it what to do with
//! [`Command`]s, and hears of it in [`Event`]s.

// (A browser has its own way to connect, and to do that beside what the window does.)
#[cfg_attr(target_arch = "wasm32", path = "web/dial.rs")]
mod dial;
#[cfg_attr(target_arch = "wasm32", path = "web/network.rs")]
pub mod start;

pub use start::start;

use crate::{
    screens::{Screens, Wanted},
    voice::{Audio, Voice},
};
use anyhow::{Result, anyhow, bail};
use bytes::Bytes;
use dial::Dialer;
use futures_util::{StreamExt, future::LocalBoxFuture, stream::FuturesUnordered};
use koeyo_common::{
    datagram::{self, Kind},
    net::{self, Connection, Ended, Fingerprint},
    proto::*,
    time::{self, Duration, Instant, timeout},
    wire::{self, MAX_TO_CLIENT, Reader},
};
use koeyo_screen::{share, surface::Canvas, watch};
#[cfg(target_arch = "wasm32")]
use serde::{Deserialize, Serialize};
use std::future::pending;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// How long the server has to hear that the client leaves.
const LEAVE_TIMEOUT: Duration = Duration::from_millis(500);

/// How often the server is pinged while the user is in a voice channel.
const PING_EVERY: Duration = Duration::from_secs(1);

// (In a browser, commands and events go from one program to another.)
#[cfg_attr(target_arch = "wasm32", derive(Serialize, Deserialize))]
pub enum Command {
    /// Connects and logs in. One [`Event::Ended`] follows sooner or later, unless
    /// [`Command::Leave`] does.
    Connect(Login),
    /// The answer to [`Event::Unknown`]: it's the right server.
    Trust,
    Tell(ToServer),
    /// Sends a file, which the server answers with [`ToClient::Uploaded`].
    Upload {
        tag: u32,
        name: String,
        content: Vec<u8>,
    },
    /// Gets a file, which comes in [`Event::Fetched`].
    Fetch(Fetch),
    /// Uses other devices.
    Audio(Audio),
    /// What to multiply someone's voice with.
    Level(UserId, f32),
    /// Shares something, or another thing than before, or in another way.
    Share(Wanted),
    StopSharing,
    /// Watches what someone shares, or goes on with that and other wishes.
    Watch(SessionId, Wishes, Canvas),
    StopWatching,
    /// Lets someone who watches what's shared control it, or nobody anymore.
    Lend(Option<SessionId>),
    /// Hands the user's mouse and keyboard to whoever lets them control what they share, or takes
    /// them back.
    Hold(bool),
    /// What the user does with them while they're someone else's.
    #[cfg(target_arch = "wasm32")]
    Hand(koeyo_screen::control::Done),
    /// The window heard of a key, by its scan code, while someone lets the user do that. Whether
    /// it's released.
    #[cfg(not(target_arch = "wasm32"))]
    Typed(u32, bool),
    /// How loud that is.
    Volume(f32),
    /// The size or the place of what shows it changed.
    Repaint,
    /// Asks for a small picture of what shows ([`watch::Event::Looks`]).
    Look,
    /// Ends the connection, or stops connecting.
    Leave,
    /// Ends the thread. [`Command::Leave`] has to come before it.
    Quit,
}

#[derive(Debug)]
#[cfg_attr(target_arch = "wasm32", derive(Serialize, Deserialize))]
pub struct Login {
    pub address: String,
    /// The fingerprint that the server has to have, if it's known.
    pub known: Option<Fingerprint>,
    /// [`ToServer::LogIn`] or [`ToServer::Register`].
    pub hello: ToServer,
    /// The devices to use in voice channels.
    pub audio: Audio,
}

// Nearly every event is something heard, which a box would only make slower.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
#[cfg_attr(target_arch = "wasm32", derive(Serialize, Deserialize))]
pub enum Event {
    /// The server isn't known yet. It's told nothing until the user trusts it.
    Unknown(Fingerprint),
    /// The server didn't let the user in, which ends the connection.
    Refused(Refusal),
    /// From [`ToClient::Welcome`] on, whatever the server says.
    Heard(ToClient),
    /// Someone starts or stops talking: this client too.
    Talks(SessionId, bool),
    /// What's wrong with the microphone or the speakers. Empty once nothing is.
    Trouble(String),
    /// How it goes with what's shared.
    Shares(share::Event),
    /// They watch that.
    Viewers(Vec<SessionId>),
    /// How it goes with what's watched, and whose that is.
    Watches(SessionId, watch::Event),
    /// What was fetched, or `None` if it couldn't be.
    Fetched(Fetch, Option<Vec<u8>>),
    /// How long a ping took to come back, while the user is in a voice channel.
    Latency(Duration),
    /// There's no connection (anymore), for this reason.
    Ended(String),
    /// That's because the user was taken off the server, which says so.
    Removed(String),
}

async fn run(mut commands: UnboundedReceiver<Command>, events: UnboundedSender<Event>) {
    while let Some(command) = commands.recv().await {
        match command {
            Command::Connect(login) => {
                if let Err(why) = visit(login, &mut commands, &events).await {
                    let _ = events.send(match why.downcast::<Removed>() {
                        Ok(Removed(why)) => Event::Removed(why),
                        Err(why) => Event::Ended(why.to_string()),
                    });
                }
            }
            Command::Quit => return,
            // What was meant for a connection that has ended.
            _ => {}
        }
    }
}

/// Until the user leaves, or an error.
async fn visit(
    login: Login,
    commands: &mut UnboundedReceiver<Command>,
    events: &UnboundedSender<Event>,
) -> Result<()> {
    let dialer = Dialer::new()?;
    let dialed = tokio::select! {
        dialed = dialer.dial(&login.address) => dialed?,
        () = left(commands) => return Ok(()),
    };
    let (connection, fingerprint) = dialed;
    let stayed = stay(&connection, fingerprint, login, commands, events).await;
    connection.close(0, "");
    let _ = timeout(LEAVE_TIMEOUT, dialer.rest()).await;
    stayed
}

/// What the user is told if the server doesn't understand this koeyo.
fn other_version() -> anyhow::Error {
    anyhow!("The server speaks another version of koeyo: it or this app needs an update.")
}

/// Waits for the user to leave.
async fn left(commands: &mut UnboundedReceiver<Command>) {
    while !matches!(commands.recv().await, Some(Command::Leave) | None) {}
}

/// A server's address as it was typed, without what only belongs in a browser.
pub fn bare(typed: &str) -> &str {
    let typed = typed.trim();
    let typed = typed.strip_prefix("https://").unwrap_or(typed);
    typed.trim_end_matches('/')
}

async fn stay(
    connection: &Connection,
    fingerprint: Fingerprint,
    login: Login,
    commands: &mut UnboundedReceiver<Command>,
    events: &UnboundedSender<Event>,
) -> Result<()> {
    match login.known {
        Some(known) if known == fingerprint => {}
        Some(_) => bail!(
            "The server at {} isn't the one you know: someone may be posing as it. Your \
             password wasn't sent. If its owner says it was set up anew, remove it from \
             koeyo's settings file. It now has the fingerprint {fingerprint}.",
            login.address
        ),
        None => {
            events.send(Event::Unknown(fingerprint))?;
            loop {
                tokio::select! {
                    command = commands.recv() => match command {
                        Some(Command::Trust) => break,
                        Some(Command::Leave) | None => return Ok(()),
                        Some(_) => {}
                    },
                    _ = connection.closed() => return Err(why_gone(connection)),
                }
            }
        }
    }

    let streams = connection.open_bi().await;
    let (mut outbox, inbox) = streams.map_err(|_| why_gone(connection))?;
    let mut inbox = Reader::new(inbox, MAX_TO_CLIENT);
    let mut voice = Voice::new(connection.clone(), login.audio, events.clone());
    let (messages, mut to_tell) = mpsc::unbounded_channel();
    let mut screens = Screens::new(connection.clone(), events.clone(), messages.clone());
    let written = outbox.write_chunk(wire::encode(&login.hello)).await;
    written.map_err(|_| why_gone(connection))?;
    let minor = net::minor(connection);
    let mut transfers = FuturesUnordered::<LocalBoxFuture<()>>::new();
    let started = Instant::now();
    let mut pings = time::interval(PING_EVERY);
    loop {
        tokio::select! {
            heard = inbox.next() => match heard {
                Ok(Some(ToClient::Refused(why))) => {
                    events.send(Event::Refused(why))?;
                    return Ok(());
                }
                Ok(Some(message)) => {
                    voice.heard(&message);
                    screens.heard(&message);
                    events.send(Event::Heard(message))?;
                }
                Ok(None) => bail!("The server ended the connection."),
                Err(wire::WireError::Read(_)) => return Err(why_gone(connection)),
                Err(e) => bail!("The server makes no sense: {e}."),
            },
            command = commands.recv() => match command {
                // (An older server doesn't understand it.)
                Some(Command::Tell(ToServer::Seen { .. })) if minor < MISSED => {}
                Some(Command::Tell(message)) => {
                    voice.told(&message);
                    messages.send(message)?;
                }
                Some(Command::Share(wanted)) => match screens.share(wanted) {
                    Ok(message) => messages.send(message)?,
                    Err(e) => {
                        let ended = share::Event::Ended(Some(format!("{e:#}")));
                        events.send(Event::Shares(ended))?;
                    }
                },
                Some(Command::StopSharing) => {
                    screens.stop_sharing();
                    messages.send(ToServer::StopSharing)?;
                }
                Some(Command::Watch(sharer, wishes, canvas)) => {
                    if !screens.is_watching(sharer) {
                        match screens.watch(sharer, canvas) {
                            Ok(player) => voice.set_stream(Some(player)),
                            Err(e) => {
                                let failed = watch::Event::Failed(format!("{e:#}"));
                                events.send(Event::Watches(sharer, failed))?;
                                continue;
                            }
                        }
                    }
                    messages.send(ToServer::Watch { sharer, wishes })?;
                }
                Some(Command::StopWatching) => {
                    voice.set_stream(None);
                    screens.stop_watching();
                    messages.send(ToServer::Unwatch)?;
                }
                Some(Command::Lend(viewer)) => screens.lend(viewer),
                Some(Command::Hold(hold)) => screens.hold(hold),
                #[cfg(target_arch = "wasm32")]
                Some(Command::Hand(done)) => screens.hand(done),
                #[cfg(not(target_arch = "wasm32"))]
                Some(Command::Typed(scan, up)) => screens.typed(scan, up),
                Some(Command::Volume(volume)) => screens.set_volume(volume),
                Some(Command::Repaint) => screens.repaint(),
                Some(Command::Look) => screens.look(),
                Some(Command::Upload { tag, name, content }) => {
                    let (connection, events) = (connection.clone(), events.clone());
                    transfers.push(Box::pin(async move {
                        if upload(&connection, tag, name, content).await.is_err() {
                            let file = Err(Refusal::NotSent);
                            let _ = events.send(Event::Heard(ToClient::Uploaded { tag, file }));
                        }
                    }));
                }
                Some(Command::Fetch(what)) => {
                    let (connection, events) = (connection.clone(), events.clone());
                    transfers.push(Box::pin(async move {
                        let fetched = fetch(&connection, &what).await.ok().filter(|c| !c.is_empty());
                        let _ = events.send(Event::Fetched(what, fetched));
                    }));
                }
                Some(Command::Audio(audio)) => voice.set_audio(audio),
                Some(Command::Level(who, level)) => voice.set_level(who, level),
                Some(Command::Leave) | None => {
                    // What the user said last, such as that they log out, goes first.
                    let mut told = false;
                    while let Ok(message) = to_tell.try_recv() {
                        let written = outbox.write_chunk(wire::encode(&message)).await;
                        written.map_err(|_| why_gone(connection))?;
                        told = true;
                    }
                    // Closing the connection would drop what wasn't sent yet.
                    if told && outbox.finish().is_ok() {
                        let _ = timeout(LEAVE_TIMEOUT, outbox.stopped()).await;
                    }
                    return Ok(());
                }
                Some(_) => {}
            },
            // (There's always one who may send more: this function.)
            Some(message) = to_tell.recv() => {
                let written = outbox.write_chunk(wire::encode(&message)).await;
                written.map_err(|_| why_gone(connection))?;
            }
            datagram = read_datagram(connection) => match datagram::open(&datagram) {
                Some((Kind::Voice, from, content)) => voice.say(from, &content),
                Some((Kind::Music, from, content)) => voice.play_music(from, &content),
                Some((Kind::Ping, _, content)) => {
                    if let Some(sent) = datagram::decode::<u64>(&content) {
                        let now = started.elapsed().as_micros() as u64;
                        let took = Duration::from_micros(now.saturating_sub(sent));
                        // (Browsers don't say how long that takes.)
                        #[cfg(target_arch = "wasm32")]
                        connection.took(took);
                        events.send(Event::Latency(took))?;
                    }
                }
                Some((kind, from, content)) => screens.take(kind, from, content),
                None => {}
            },
            () = voice.wait() => voice.look(),
            _ = pings.tick() => if let Some(me) = voice.in_channel() {
                let now = started.elapsed().as_micros() as u64;
                net::send_soon(connection, datagram::encode(Kind::Ping, me, &now));
            },
            Some(()) = transfers.next() => {}
        }
    }
}

/// Sends a file on a stream of its own: what it is, then what's in it.
async fn upload(connection: &Connection, tag: u32, name: String, content: Vec<u8>) -> Result<()> {
    let mut stream = connection.open_uni().await?;
    let size = content.len() as u64;
    stream
        .write_chunk(wire::encode(&Upload { tag, name, size }))
        .await?;
    stream.write_chunk(content.into()).await?;
    stream.finish()?;
    stream.stopped().await?;
    Ok(())
}

/// Asks for a file on a stream of its own, which the server answers with all of it, or
/// nothing.
async fn fetch(connection: &Connection, what: &Fetch) -> Result<Vec<u8>> {
    let (mut ask, mut answer) = connection.open_bi().await?;
    ask.write_chunk(wire::encode(what)).await?;
    ask.finish()?;
    Ok(answer.read_to_end(MAX_FILE as usize + 1024).await?)
}

/// What's said or shown next, if there's anything. When the connection ends, it's the stream
/// that tells.
async fn read_datagram(connection: &Connection) -> Bytes {
    match connection.read_datagram().await {
        Ok(datagram) => datagram,
        Err(_) => pending().await,
    }
}

/// The user was taken off the server: what it says of that.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Removed(String);

/// What to tell the user once the connection doesn't work anymore.
fn why_gone(connection: &Connection) -> anyhow::Error {
    match connection.ended() {
        Some(Ended::Closed { code, reason }) if code == net::REMOVED => Removed(reason).into(),
        Some(Ended::Closed { code, .. }) if code == net::OTHER_VERSION => other_version(),
        Some(Ended::Closed { reason, .. }) if !reason.is_empty() => anyhow!(
            "The server ended the connection: {}.",
            reason.trim_end_matches('.')
        ),
        Some(Ended::Lost) => anyhow!("The connection to the server was lost."),
        Some(Ended::Broken(why)) => anyhow!("The connection to the server broke: {why}."),
        Some(Ended::Closed { .. } | Ended::Left) | None => {
            anyhow!("The server ended the connection.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It would end the connection.
    #[tokio::test]
    async fn older_servers_are_not_told_what_they_do_not_know() {
        for (version, knows) in [(NEWER[0], true), (NEWER[1], false), (VERSION, false)] {
            let any = "127.0.0.1:0".parse().unwrap();
            let server = net::listen(any, net::Identity::generate().unwrap()).unwrap();
            let addr = server.local_addr().unwrap();
            let told = tokio::spawn(async move {
                let connection = net::accept(server.accept().await.unwrap()).await.unwrap();
                let (_outbox, inbox) = connection.accept_bi().await.unwrap();
                let mut inbox = Reader::<ToServer>::new(inbox, wire::MAX_TO_SERVER);
                let mut seen = false;
                loop {
                    match inbox.next().await.unwrap().unwrap() {
                        ToServer::Seen { .. } => seen = true,
                        ToServer::Leave => return seen,
                        _ => {}
                    }
                }
            });
            let started = net::client_speaking(&[version]).unwrap();
            let (connection, fingerprint) = net::connect(&started, addr).await.unwrap();
            let login = Login {
                address: addr.to_string(),
                known: Some(fingerprint),
                hello: ToServer::CanControl,
                audio: Audio::default(),
            };
            let (commands, mut inbox) = mpsc::unbounded_channel();
            let (events, _heard) = mpsc::unbounded_channel();
            let (channel, message) = (ChannelId(1), MessageId(2));
            for message in [ToServer::Seen { channel, message }, ToServer::Leave] {
                commands.send(Command::Tell(message)).unwrap();
            }
            tokio::select! {
                seen = told => assert_eq!(seen.unwrap(), knows),
                left = stay(&connection, fingerprint, login, &mut inbox, &events) => {
                    panic!("{left:?}")
                }
            }
        }
    }

    #[test]
    fn addresses_may_be_links() {
        for (typed, expected) in [
            (" chat.example.com ", "chat.example.com"),
            ("https://chat.example.com", "chat.example.com"),
            ("https://chat.example.com:99/", "chat.example.com:99"),
            ("[::1]:99", "[::1]:99"),
            ("https://", ""),
        ] {
            assert_eq!(bare(typed), expected, "{typed}");
        }
    }
}
