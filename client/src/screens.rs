//! What the user shares, and what they watch: the part that goes over the network. (How it looks
//! in the window is up to [`crate::stage`].)

use crate::{net::Event, voice::stream::Player};
use anyhow::Result;
use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    net::{Connection, send_soon, set_video},
    proto::*,
    sound::{self, BITRATE, Recorder},
};
use koeyo_screen::{
    Network,
    capture::Target,
    share::{self, Share},
    sound::Recording,
    surface::Canvas,
    watch::Watch,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

/// What the user wants to share, and how.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub struct Wanted {
    pub target: Target,
    /// What others see it called.
    pub title: String,
    pub sound: bool,
    /// The most pictures per second, and bits.
    pub fps: u32,
    pub bitrate: u32,
    /// See [`share::Settings::game`].
    pub game: bool,
}

/// The way to the server, for the threads that share and watch.
struct Line(Connection);

impl Network for Line {
    fn send(&self, datagram: Bytes) {
        self.0.send_datagram(datagram);
    }

    fn rtt(&self) -> Duration {
        self.0.rtt()
    }

    fn room(&self) -> usize {
        self.0.room()
    }
}

pub struct Screens {
    connection: Connection,
    events: UnboundedSender<Event>,
    /// What's to be told the server by the thread that shares.
    messages: UnboundedSender<ToServer>,
    /// This client. (Nobody, until it's welcome.)
    me: SessionId,
    shared: Option<Shared>,
    watched: Option<Watched>,
    /// How many times control was lent.
    loans: u32,
}

struct Shared {
    share: Arc<Share>,
    /// Its sound, and what it's of.
    recording: Option<(Target, Recording)>,
}

struct Watched {
    sharer: SessionId,
    watch: Watch,
    /// Who plays its sound, which the speakers have too.
    player: Arc<Mutex<Player>>,
}

impl Screens {
    pub fn new(
        connection: Connection,
        events: UnboundedSender<Event>,
        messages: UnboundedSender<ToServer>,
    ) -> Self {
        Self {
            connection,
            events,
            messages,
            me: SessionId::default(),
            shared: None,
            watched: None,
            loans: 0,
        }
    }

    /// Takes note of what the server says.
    pub fn heard(&mut self, message: &ToClient) {
        match message {
            ToClient::Welcome { session, .. } => {
                self.me = *session;
                if koeyo_screen::CONTROLLED {
                    let _ = self.messages.send(ToServer::CanControl);
                }
            }
            ToClient::Lent { sharer, loan } => self.lent(*sharer, *loan),
            _ => {}
        }
        let Some(Shared { share, .. }) = &self.shared else {
            return;
        };
        match *message {
            ToClient::Watched { viewer, wishes } => share.watch(viewer, wishes),
            ToClient::Unwatched(viewer) => share.unwatch(viewer),
            ToClient::Room(room) => return share.set_room(room.into()),
            ToClient::NotDone(Refusal::CannotControl) => return share.take_back(),
            _ => return,
        }
        let _ = self.events.send(Event::Viewers(share.viewers()));
    }

    /// Someone lets the user control what they share, or not anymore.
    fn lent(&mut self, sharer: SessionId, loan: Option<Loan>) {
        if let Some(watched) = self.watched.as_mut().filter(|w| w.sharer == sharer)
            && let Err(e) = watched.watch.lend(loan)
        {
            warn!("can't control what's shared: {e:#}");
        }
    }

    /// Lets someone who watches what's shared control it, or nobody anymore.
    pub fn lend(&mut self, viewer: Option<SessionId>) {
        let Some(Shared { share, .. }) = &self.shared else {
            return;
        };
        // (It's over here before anyone hears of it.)
        share.take_back();
        let to = viewer.map(|viewer| {
            self.loans += 1;
            (viewer, Loan(self.loans))
        });
        if let Some((viewer, loan)) = to {
            match share.lend(viewer, loan) {
                Ok(true) => {}
                Ok(false) => return, // they just left, which the window hears of
                Err(e) => warn!("can't lend control: {e:#}"),
            }
        }
        let _ = self.messages.send(ToServer::Lend(to));
    }

    /// Hands the user's mouse and keyboard to the sharer, or takes them back.
    pub fn hold(&self, hold: bool) {
        if let Some(watched) = &self.watched {
            watched.watch.hold(hold);
        }
    }

    /// What the user does with them while they're the sharer's.
    #[cfg(target_arch = "wasm32")]
    pub fn hand(&self, done: koeyo_screen::control::Done) {
        if let Some(watched) = &self.watched {
            watched.watch.hand(done);
        }
    }

    /// The window heard of a key, by its scan code, which may be for the sharer.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn typed(&self, scan: u32, up: bool) {
        if let Some(watched) = &self.watched {
            watched.watch.typed(scan, up);
        }
    }

    /// Shares something, or another thing than before, or in another way. Returns what to tell
    /// the server.
    pub fn share(&mut self, wanted: Wanted) -> Result<ToServer> {
        let settings = share::Settings {
            target: wanted.target,
            fps: wanted.fps,
            bitrate: wanted.bitrate,
            game: wanted.game,
        };
        let shared = match &mut self.shared {
            Some(shared) => {
                shared.share.set(settings);
                shared
            }
            none => {
                let line = Arc::new(Line(self.connection.clone()));
                let (events, messages) = (self.events.clone(), self.messages.clone());
                let tell = move |event| match event {
                    share::Event::Give(viewer, rendition) => {
                        let _ = messages.send(ToServer::Give { viewer, rendition });
                    }
                    event => {
                        let _ = events.send(Event::Shares(event));
                    }
                };
                none.insert(Shared {
                    share: Arc::new(Share::start(self.me, settings, line, tell)?),
                    recording: None,
                })
            }
        };
        let recorded = shared.recording.as_ref().map(|(target, _)| *target);
        if recorded != wanted.sound.then_some(wanted.target) {
            shared.recording = None;
        }
        if wanted.sound && shared.recording.is_none() {
            let recording = record(wanted.target, &shared.share, &self.connection, self.me);
            shared.recording = recording
                .inspect_err(|e| warn!("can't share sound: {e:#}"))
                .ok()
                .map(|recording| (wanted.target, recording));
        }
        self.make_room();
        Ok(ToServer::Share(Sharing {
            title: wanted.title,
            sound: wanted.sound,
        }))
    }

    pub fn stop_sharing(&mut self) {
        self.shared = None;
        self.make_room();
    }

    /// Shows what someone shares. Returns who plays its sound.
    pub fn watch(&mut self, sharer: SessionId, canvas: Canvas) -> Result<Arc<Mutex<Player>>> {
        // (One that's left may still be drawing. It's to stop before the next one starts.)
        self.watched = None;
        let events = self.events.clone();
        let tell = move |event| {
            let _ = events.send(Event::Watches(sharer, event));
        };
        let line = Arc::new(Line(self.connection.clone()));
        let player = Arc::new(Mutex::new(Player::new()));
        self.watched = Some(Watched {
            sharer,
            watch: Watch::start(self.me, sharer, canvas, line, tell)?,
            player: player.clone(),
        });
        self.make_room();
        Ok(player)
    }

    pub fn is_watching(&self, sharer: SessionId) -> bool {
        let watched = self.watched.as_ref();
        watched.is_some_and(|watched| watched.sharer == sharer)
    }

    pub fn stop_watching(&mut self) {
        self.watched = None;
        self.make_room();
    }

    /// The window's size or place changed.
    pub fn repaint(&self) {
        if let Some(watched) = &self.watched {
            watched.watch.repaint();
        }
    }

    /// Asks for a small picture of what's watched.
    pub fn look(&self) {
        if let Some(watched) = &self.watched {
            watched.watch.look();
        }
    }

    /// How loud it's to be.
    pub fn set_volume(&self, volume: f32) {
        if let Some(watched) = &self.watched {
            watched.player.lock().unwrap().volume = volume;
        }
    }

    /// Pictures need more room in the network than what's said.
    fn make_room(&self) {
        let has_video = self.shared.is_some() || self.watched.is_some();
        set_video(&self.connection, has_video);
    }

    /// Takes what came in a datagram of someone's, except what's said.
    pub fn take(&self, kind: Kind, from: SessionId, content: Bytes) {
        match kind {
            Kind::Video | Kind::Tight | Kind::Clock | Kind::Sound | Kind::Pointer => {
                let Some(watched) = self.watched.as_ref().filter(|w| w.sharer == from) else {
                    return; // what was on its way when it ended
                };
                if kind != Kind::Sound {
                    watched.watch.datagram(kind, content);
                } else if let Some(packet) = sound::Packet::decode(&content) {
                    watched.player.lock().unwrap().add(packet);
                }
            }
            Kind::Report | Kind::Missing => {
                let Some(Shared { share, .. }) = &self.shared else {
                    return;
                };
                if kind == Kind::Missing {
                    if let Some(missing) = datagram::decode(&content) {
                        share.send_again(&missing);
                    }
                } else if let Some(report) = datagram::decode(&content) {
                    share.report(from, &report);
                }
            }
            Kind::Input => {
                if let Some(Shared { share, .. }) = &self.shared {
                    share.input(from, content);
                }
            }
            Kind::Voice | Kind::Music | Kind::Ping => {}
        }
    }
}

/// Sends what can be heard of `target`, while someone wants to hear it.
fn record(
    target: Target,
    share: &Arc<Share>,
    connection: &Connection,
    me: SessionId,
) -> Result<Recording> {
    let (share, connection) = (Arc::downgrade(share), connection.clone());
    let mut recorder = Recorder::new(BITRATE);
    Recording::start(target, move |samples| {
        // (Without it, this is about to end.)
        let Some(share) = share.upgrade().filter(|share| share.is_heard()) else {
            return;
        };
        recorder.hear(samples, share.sound_loss(), |packet| {
            send_soon(&connection, packet.encode(Kind::Sound, me));
        });
    })
}
