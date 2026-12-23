//! The connection to the server, on a thread of its own: the window tells it what to do with
//! [`Command`]s, and hears of it in [`Event`]s.

use crate::{
    screens::{Screens, Wanted},
    voice::{Audio, Voice},
};
use anyhow::{Result, anyhow, bail};
use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    net::{self, Fingerprint},
    proto::*,
    wire::{self, MAX_TO_CLIENT, Reader},
};
use koeyo_screen::{share, surface::Canvas, watch};
use quinn::{Connection, ConnectionError, Endpoint, VarInt};
use std::{
    future::pending,
    io,
    net::{IpAddr, SocketAddr},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{
    net::lookup_host,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinSet,
    time::{sleep, timeout},
};

/// How long each of a server's addresses has to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long each has before the next one is tried as well.
const HEAD_START: Duration = Duration::from_millis(250);

/// How long the server has to hear that the client leaves.
const LEAVE_TIMEOUT: Duration = Duration::from_millis(500);

/// How long that may keep the app from quitting.
const QUIT_TIMEOUT: Duration = Duration::from_secs(1);

/// How often the server is pinged while the user is in a voice channel.
const PING_EVERY: Duration = Duration::from_secs(1);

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
    /// The window heard of a key, by its scan code, while someone lets the user do that. Whether
    /// it's released.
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

pub struct Network {
    commands: UnboundedSender<Command>,
    events: Option<UnboundedReceiver<Event>>,
    thread: JoinHandle<()>,
}

pub fn start() -> io::Result<Network> {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (outbox, events) = mpsc::unbounded_channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let thread = thread::Builder::new()
        .name("network".into())
        .spawn(move || runtime.block_on(run(inbox, outbox)))?;
    Ok(Network {
        commands,
        events: Some(events),
        thread,
    })
}

impl Network {
    pub fn commands(&self) -> UnboundedSender<Command> {
        self.commands.clone()
    }

    /// What happens. There's only one to give.
    pub fn events(&mut self) -> UnboundedReceiver<Event> {
        self.events.take().expect("taken once")
    }

    /// Leaves the server, if there's a connection, and ends the thread (unless that takes
    /// too long).
    pub fn stop(self) {
        let _ = self.commands.send(Command::Leave);
        let _ = self.commands.send(Command::Quit);
        let deadline = Instant::now() + QUIT_TIMEOUT;
        while !self.thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }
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
    let endpoint = net::client().map_err(|e| anyhow!("Can't use the network: {e}."))?;
    let dialed = tokio::select! {
        dialed = dial(&endpoint, &login.address) => dialed?,
        () = left(commands) => return Ok(()),
    };
    let (connection, fingerprint) = dialed;
    let stayed = stay(&connection, fingerprint, login, commands, events).await;
    connection.close(VarInt::from_u32(0), b"");
    let _ = timeout(LEAVE_TIMEOUT, endpoint.wait_idle()).await;
    stayed
}

/// Waits for the user to leave.
async fn left(commands: &mut UnboundedReceiver<Command>) {
    while !matches!(commands.recv().await, Some(Command::Leave) | None) {}
}

async fn dial(endpoint: &Endpoint, address: &str) -> Result<(Connection, Fingerprint)> {
    let addrs = resolve(address)
        .await
        .map_err(|e| anyhow!("Can't find {address}: {e}."))?;
    dial_any(endpoint, address, addrs).await
}

/// Connects to whichever of `addrs`, which `address` stands for, answers first.
async fn dial_any(
    endpoint: &Endpoint,
    address: &str,
    addrs: Vec<SocketAddr>,
) -> Result<(Connection, Fingerprint)> {
    // One that doesn't work may just never answer, such as an IPv6 address where only IPv4
    // gets through. So don't wait for that, and take the first that answers.
    let mut attempts = JoinSet::new();
    for (start, addr) in (0..).map(|i| HEAD_START * i).zip(addrs) {
        let endpoint = endpoint.clone();
        attempts.spawn(async move {
            sleep(start).await;
            timeout(CONNECT_TIMEOUT, net::connect(&endpoint, addr)).await
        });
    }
    let mut failed = anyhow!("Can't find {address}.");
    while let Some(attempt) = attempts.join_next().await {
        failed = match attempt? {
            Ok(Ok(connected)) => return Ok(connected),
            Ok(Err(e)) if net::is_other_version(&*e) => {
                bail!("The server speaks another version of koeyo: it or this app needs an update.")
            }
            Ok(Err(e)) => anyhow!("Can't connect to {address}: {e}."),
            Err(_) => anyhow!("No answer from {address}. Is the server running?"),
        };
    }
    Err(failed)
}

/// A server's address as it was typed, without what only belongs in a browser.
pub fn bare(typed: &str) -> &str {
    let typed = typed.trim();
    let typed = typed.strip_prefix("https://").unwrap_or(typed);
    typed.trim_end_matches('/')
}

/// The addresses that `address` stands for: a host's name or an IP address, and a port if it
/// isn't the usual one.
async fn resolve(address: &str) -> io::Result<Vec<SocketAddr>> {
    let bare = address.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![(ip, DEFAULT_PORT).into()]);
    }
    Ok(match address.contains(':') {
        true => lookup_host(address).await?.collect(),
        false => lookup_host((address, DEFAULT_PORT)).await?.collect(),
    })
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
    let mut transfers = JoinSet::new();
    let started = Instant::now();
    let mut pings = tokio::time::interval(PING_EVERY);
    pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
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
                Some(Command::Typed(scan, up)) => screens.typed(scan, up),
                Some(Command::Volume(volume)) => screens.set_volume(volume),
                Some(Command::Repaint) => screens.repaint(),
                Some(Command::Look) => screens.look(),
                Some(Command::Upload { tag, name, content }) => {
                    let (connection, events) = (connection.clone(), events.clone());
                    transfers.spawn(async move {
                        if upload(&connection, tag, name, content).await.is_err() {
                            let file = Err(Refusal::NotSent);
                            let _ = events.send(Event::Heard(ToClient::Uploaded { tag, file }));
                        }
                    });
                }
                Some(Command::Fetch(what)) => {
                    let (connection, events) = (connection.clone(), events.clone());
                    transfers.spawn(async move {
                        let fetched = fetch(&connection, &what).await.ok().filter(|c| !c.is_empty());
                        let _ = events.send(Event::Fetched(what, fetched));
                    });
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
            Some(_) = transfers.join_next() => {}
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

/// What to tell the user once the connection doesn't work anymore.
/// The user was taken off the server: what it says of that.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Removed(String);

fn why_gone(connection: &Connection) -> anyhow::Error {
    match connection.close_reason() {
        Some(ConnectionError::ApplicationClosed(close)) if close.error_code == net::REMOVED => {
            Removed(String::from_utf8_lossy(&close.reason).into_owned()).into()
        }
        Some(ConnectionError::ApplicationClosed(close)) if !close.reason.is_empty() => {
            let reason = String::from_utf8_lossy(&close.reason);
            anyhow!(
                "The server ended the connection: {}.",
                reason.trim_end_matches('.')
            )
        }
        Some(ConnectionError::TimedOut | ConnectionError::Reset) => {
            anyhow!("The connection to the server was lost.")
        }
        Some(ConnectionError::ApplicationClosed(_)) | None => {
            anyhow!("The server ended the connection.")
        }
        Some(e) => anyhow!("The connection to the server broke: {e}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn silent_addresses_hold_nothing_up() {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let any = "127.0.0.1:0".parse().unwrap();
        let server = net::listen(any, net::Identity::generate().unwrap()).unwrap();
        let addrs = vec![silent.local_addr().unwrap(), server.local_addr().unwrap()];
        tokio::spawn(async move { server.accept().await.unwrap().await });
        let endpoint = net::client().unwrap();
        let start = Instant::now();
        dial_any(&endpoint, "both", addrs).await.unwrap();
        assert!(start.elapsed() < CONNECT_TIMEOUT / 2);
    }

    /// It would end the connection.
    #[tokio::test]
    async fn older_servers_are_not_told_what_they_do_not_know() {
        for (version, knows) in [(NEWER[0], true), (NEWER[1], false), (VERSION, false)] {
            let any = "127.0.0.1:0".parse().unwrap();
            let server = net::listen(any, net::Identity::generate().unwrap()).unwrap();
            let addr = server.local_addr().unwrap();
            let told = tokio::spawn(async move {
                let connection = server.accept().await.unwrap().await.unwrap();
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
            let endpoint = net::client_speaking(&[version]).unwrap();
            let (connection, fingerprint) = net::connect(&endpoint, addr).await.unwrap();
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

    #[tokio::test]
    async fn addresses_may_leave_out_the_port() {
        for (address, expected) in [
            ("127.0.0.1", "127.0.0.1:54288"),
            ("127.0.0.1:99", "127.0.0.1:99"),
            ("::1", "[::1]:54288"),
            ("[::1]", "[::1]:54288"),
            ("[::1]:99", "[::1]:99"),
        ] {
            let resolved = resolve(address).await.unwrap();
            assert_eq!(resolved, [expected.parse().unwrap()], "{address}");
        }
        let port = |addrs: Vec<SocketAddr>| addrs[0].port();
        assert_eq!(port(resolve("localhost").await.unwrap()), DEFAULT_PORT);
        assert_eq!(port(resolve("localhost:99").await.unwrap()), 99);
        assert!(resolve("localhost:port").await.is_err());
    }
}
