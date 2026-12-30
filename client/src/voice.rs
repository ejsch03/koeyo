//! The user's side of voice channels: who else is there, and the microphone and speakers.

// (Browsers have their own ways to microphones and speakers.)
#[cfg_attr(target_arch = "wasm32", path = "web/devices.rs")]
mod devices;
mod listen;
pub mod stream;
mod talk;

pub use devices::{all as devices, play_once};
#[cfg(target_arch = "wasm32")]
pub use devices::{hear_microphone, hear_speakers};

use crate::net::Event;
use bytes::Bytes;
use devices::Devices;
use koeyo_common::{
    net::{Connection, send_soon},
    proto::*,
    sound::{self, CHANNELS},
    time::{self, Duration, Instant},
    voice::{Packet, RATE},
};
use listen::{Listener, limit};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};
use stream::Player;
use talk::{BLOCK, Talker};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

/// How long after the last packet someone doesn't talk anymore, if the last ones got lost.
const FELL_SILENT: Duration = Duration::from_millis(300);

/// What was played is kept for the echo canceller for this long: 200 ms. It only takes that
/// long if the microphone is off.
const PLAYED: usize = RATE / 5;

/// The devices to use, and how.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    /// `None` for the system's choice.
    pub microphone: Option<String>,
    pub speakers: Option<String>,
    /// Don't remove the noise.
    pub keep_noise: bool,
}

/// What the client knows of voice channels while it's connected.
pub struct Voice {
    connection: Connection,
    events: UnboundedSender<Event>,
    /// This client. (Nobody, until it's welcome.)
    me: Option<SessionId>,
    /// Everyone in a voice channel.
    members: HashMap<SessionId, Member>,
    state: VoiceState,
    audio: Audio,
    /// While the user is in a channel.
    devices: Option<Devices>,
    /// Those who talk, and when they were last heard.
    talking: HashMap<SessionId, Instant>,
    /// How loud the user wants someone, if not as they come.
    levels: HashMap<UserId, f32>,
}

impl Voice {
    pub fn new(connection: Connection, audio: Audio, events: UnboundedSender<Event>) -> Self {
        Self {
            connection,
            events,
            me: None,
            members: HashMap::new(),
            state: VoiceState::default(),
            audio,
            devices: None,
            talking: HashMap::new(),
            levels: HashMap::new(),
        }
    }

    /// Takes note of what the server says.
    pub fn heard(&mut self, message: &ToClient) {
        match message {
            ToClient::Welcome {
                session, in_voice, ..
            } => {
                self.me = Some(*session);
                self.members = in_voice.iter().map(|m| (m.session, m.clone())).collect();
            }
            ToClient::InVoice(member) => {
                let before = self.members.insert(member.session, member.clone());
                if before.is_none_or(|before| before.channel != member.channel) {
                    self.moved(member.session);
                }
            }
            ToClient::OutOfVoice(who) => {
                self.members.remove(who);
                self.moved(*who);
            }
            _ => {}
        }
        if let Some(devices) = &self.devices {
            devices.shared.audience.store(self.has_audience(), Relaxed);
        }
    }

    /// The user's session, while they're in a voice channel.
    pub fn in_channel(&self) -> Option<SessionId> {
        self.here().and(self.me)
    }

    /// Where the user is.
    fn here(&self) -> Option<ChannelId> {
        Some(self.members.get(&self.me?)?.channel)
    }

    /// Whether anyone else hears the user.
    fn has_audience(&self) -> bool {
        let hears = |m: &Member| Some(m.session) != self.me && !m.state.deafened;
        let there = |m: &&Member| Some(m.channel) == self.here();
        self.members.values().filter(there).any(hears)
    }

    /// Someone entered or left a channel.
    fn moved(&mut self, who: SessionId) {
        if Some(who) != self.me {
            self.fell_silent(who);
            if let Some(devices) = &self.devices {
                devices.shared.listener.lock().unwrap().forget(who);
                let mut music = devices.shared.music.lock().unwrap();
                if music.as_ref().is_some_and(|(playing, _)| *playing == who) {
                    *music = None;
                }
            }
            return;
        }
        // Everyone else is heard no more, or not yet.
        for who in self.talking.keys().copied().collect::<Vec<_>>() {
            self.fell_silent(who);
        }
        match &self.devices {
            Some(devices) if self.here().is_some() => {
                devices.shared.listener.lock().unwrap().forget_all();
                *devices.shared.music.lock().unwrap() = None;
            }
            None if self.here().is_some() => {
                let shared = Shared::new(self.connection.clone(), who, self.events.clone());
                let started = Devices::start(shared, self.state, self.audio.clone());
                self.devices = started
                    .inspect_err(|e| warn!("can't start a thread for sound: {e}"))
                    .ok();
            }
            _ => self.devices = None,
        }
    }

    /// Takes note of what the user wants, so it works before the server knows.
    pub fn told(&mut self, message: &ToServer) {
        if let ToServer::Join { state, .. } | ToServer::SetVoiceState(state) = message {
            self.state = *state;
            if let Some(devices) = &self.devices {
                devices.set_state(*state);
            }
        }
    }

    pub fn set_audio(&mut self, audio: Audio) {
        if let Some(devices) = &self.devices {
            devices.set_audio(audio.clone());
        }
        self.audio = audio;
    }

    /// What to multiply someone's voice with, from their next packet on.
    pub fn set_level(&mut self, who: UserId, level: f32) {
        self.levels.insert(who, level);
    }

    /// Takes what someone says, as it came in a datagram.
    pub fn say(&mut self, from: SessionId, content: &Bytes) {
        let Some(packet) = Packet::decode(content) else {
            return;
        };
        // It may be from just before someone moved.
        let there = self.members.get(&from);
        let there = there.filter(|member| Some(member.channel) == self.here());
        let (Some(devices), Some(member)) = (&self.devices, there) else {
            return;
        };
        if self.state.deafened {
            return;
        }
        let level = self.levels.get(&member.user.id).copied().unwrap_or(1.0);
        let last = packet.last;
        let mut listener = devices.shared.listener.lock().unwrap();
        listener.add(from, packet);
        listener.set_level(from, level);
        drop(listener);
        if last {
            self.fell_silent(from);
        } else if self.talking.insert(from, Instant::now()).is_none() {
            let _ = self.events.send(Event::Talks(from, true));
        }
    }

    /// Takes the bot's music, as it came in a datagram.
    pub fn play_music(&mut self, from: SessionId, content: &Bytes) {
        let Some(packet) = sound::Packet::decode(content) else {
            return;
        };
        let there = self.members.get(&from);
        let there = there.filter(|member| Some(member.channel) == self.here());
        let (Some(devices), Some(bot)) = (&self.devices, there) else {
            return;
        };
        if self.state.deafened {
            return;
        }
        let level = self.levels.get(&bot.user.id).copied().unwrap_or(1.0);
        let mut music = devices.shared.music.lock().unwrap();
        if music.as_ref().is_none_or(|(playing, _)| *playing != from) {
            *music = Some((from, Player::new()));
        }
        let (_, player) = music.as_mut().expect("it's there");
        player.volume = level;
        player.add(packet);
    }

    /// Plays the sound of what's watched as well.
    pub fn set_stream(&self, player: Option<Arc<Mutex<Player>>>) {
        if let Some(devices) = &self.devices {
            *devices.shared.stream.lock().unwrap() = player;
        }
    }

    fn fell_silent(&mut self, who: SessionId) {
        if self.talking.remove(&who).is_some() {
            let _ = self.events.send(Event::Talks(who, false));
        }
    }

    /// Returns when it's time to look whether someone fell silent.
    pub async fn wait(&self) {
        let since = self.talking.values().min();
        time::sleep_until(since.map(|since| *since + FELL_SILENT)).await;
    }

    pub fn look(&mut self) {
        let silent = self.talking.iter().filter(|t| t.1.elapsed() >= FELL_SILENT);
        for who in silent.map(|(who, _)| *who).collect::<Vec<_>>() {
            self.fell_silent(who);
        }
    }
}

/// What the speakers and the microphone need, wherever they're used from.
struct Shared {
    connection: Connection,
    me: SessionId,
    events: UnboundedSender<Event>,
    listener: Mutex<Listener>,
    /// Who plays the sound of what's watched, if anything is.
    stream: Mutex<Option<Arc<Mutex<Player>>>>,
    /// The bot's music, if it plays where the user is, and the bot's session.
    music: Mutex<Option<(SessionId, Player)>>,
    /// Whether anyone else hears the user. If not, nothing is sent.
    audience: AtomicBool,
    /// What was played, for the echo canceller.
    played: Mutex<VecDeque<f32>>,
    /// It's there once the microphone was. It learns the room and the voice, so it stays.
    talker: Mutex<Option<Talker>>,
}

impl Shared {
    // (A browser's connection stays where it is, and so does all of this.)
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    fn new(connection: Connection, me: SessionId, events: UnboundedSender<Event>) -> Arc<Self> {
        Arc::new(Self {
            connection,
            me,
            events,
            listener: Mutex::default(),
            stream: Mutex::default(),
            music: Mutex::default(),
            audience: AtomicBool::default(),
            played: Mutex::default(),
            talker: Mutex::default(),
        })
    }

    /// What the speakers play next, on the left and on the right. (`mono` is only kept so that
    /// there's no need to make one each time.)
    fn play(&self, out: &mut [[f32; CHANNELS]], mono: &mut Vec<f32>) {
        mono.resize(out.len(), 0.0);
        self.listener.lock().unwrap().play(mono);
        for (out, sample) in out.iter_mut().zip(&*mono) {
            *out = [*sample; CHANNELS];
        }
        if let Some(stream) = &*self.stream.lock().unwrap() {
            let mut stream = stream.lock().unwrap();
            stream.play(out);
            stream.played(out.len());
        }
        if let Some((_, music)) = &mut *self.music.lock().unwrap() {
            music.play(out);
            music.played(out.len());
        }
        for (out, mono) in out.iter_mut().zip(&mut *mono) {
            *out = out.map(limit);
            // What both play is what the microphone hears.
            *mono = f32::midpoint(out[0], out[1]);
        }
        if devices::ECHOES {
            let mut played = self.played.lock().unwrap();
            played.extend(&*mono);
            let over = played.len().saturating_sub(PLAYED);
            played.drain(..over);
        }
    }

    /// Makes ready to hear a microphone with that many samples per second, which was off for so
    /// long if it was on before.
    fn listen(&self, rate: u32, keep_noise: bool, off: Option<Duration>) {
        let mut talker = self.talker.lock().unwrap();
        if talker.as_ref().is_none_or(|t| t.rate() != rate) {
            let talker = talker.insert(Talker::new(rate, !keep_noise, devices::ECHOES));
            if !keep_noise {
                devices::teach(talker);
            }
        }
        if let (Some(talker), Some(off)) = (&mut *talker, off) {
            talker.skip(off);
        }
    }

    /// Takes what the microphone hears, and sends what's to be sent of it. `talked` is whether
    /// the user did just before.
    fn hear(&self, samples: impl IntoIterator<Item = f32>, talked: &mut bool) {
        let mut talker = self.talker.lock().unwrap();
        let Some(talker) = &mut *talker else { return };
        if devices::ECHOES {
            let mut block = [0.0; BLOCK];
            loop {
                let mut played = self.played.lock().unwrap();
                if played.len() < BLOCK {
                    break;
                }
                for (block, sample) in block.iter_mut().zip(played.drain(..BLOCK)) {
                    *block = sample;
                }
                drop(played);
                talker.played(&block);
            }
        }
        talker.hear(samples, |packet| {
            if self.audience.load(Relaxed) {
                send_soon(&self.connection, packet.encode(self.me));
            }
        });
        if talker.is_talking() != *talked {
            *talked = talker.is_talking();
            let _ = self.events.send(Event::Talks(self.me, *talked));
        }
    }

    /// Nothing comes from the microphone anymore.
    fn stop(&self) {
        if let Some(talker) = &mut *self.talker.lock().unwrap() {
            talker.stop(|last| send_soon(&self.connection, last.encode(self.me)));
        }
        let _ = self.events.send(Event::Talks(self.me, false));
    }

    /// Has the microphone be heard in another way, from the start.
    fn forget_talker(&self) {
        *self.talker.lock().unwrap() = None;
    }
}

/// What the voice of those who talk is sent at, in kilobits per second.
pub const KBPS: u32 = talk::BITRATE / 1000;
