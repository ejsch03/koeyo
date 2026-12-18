//! The user's side of voice channels: who else is there, and the microphone and speakers.

mod listen;
pub mod stream;
mod talk;

use crate::net::Event;
use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use cpal::{
    BufferSize, Device, DeviceId, ErrorKind, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use koeyo_common::{
    net::send_soon,
    proto::*,
    sound::{self, CHANNELS},
    voice::{Packet, RATE},
};
use listen::{Listener, limit};
use quinn::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use stream::Player;
use talk::{BLOCK, Talker};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};

/// How long after the last packet someone doesn't talk anymore, if the last ones got lost.
const FELL_SILENT: Duration = Duration::from_millis(300);

/// How long until a device that doesn't work is tried again.
const RETRY: Duration = Duration::from_secs(2);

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
                let started = Devices::start(
                    self.connection.clone(),
                    who,
                    self.events.clone(),
                    self.state,
                    self.audio.clone(),
                );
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
                devices.order(Order::State(*state));
            }
        }
    }

    pub fn set_audio(&mut self, audio: Audio) {
        if let Some(devices) = &self.devices {
            devices.order(Order::Audio(audio.clone()));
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
        match self.talking.values().min() {
            Some(since) => tokio::time::sleep_until((*since + FELL_SILENT).into()).await,
            None => std::future::pending().await,
        }
    }

    pub fn look(&mut self) {
        let silent = self.talking.iter().filter(|t| t.1.elapsed() >= FELL_SILENT);
        for who in silent.map(|(who, _)| *who).collect::<Vec<_>>() {
            self.fell_silent(who);
        }
    }
}

/// What the threads that the system plays and records on need.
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

enum Order {
    State(VoiceState),
    Audio(Audio),
    /// A device stopped working.
    Broken(Side, cpal::Error),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Microphone,
    Speakers,
}

/// The thread that opens and closes the devices, which may take a while.
struct Devices {
    shared: Arc<Shared>,
    orders: Sender<Order>,
}

impl Devices {
    fn start(
        connection: Connection,
        me: SessionId,
        events: UnboundedSender<Event>,
        state: VoiceState,
        audio: Audio,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            connection,
            me,
            events,
            listener: Mutex::default(),
            stream: Mutex::default(),
            music: Mutex::default(),
            audience: AtomicBool::default(),
            played: Mutex::default(),
            talker: Mutex::default(),
        });
        let (orders, inbox) = mpsc::channel();
        let keeper = Keeper {
            shared: shared.clone(),
            orders: orders.clone(),
            state,
            audio,
            microphone: None,
            speakers: None,
            off_since: None,
            trouble: String::new(),
        };
        thread::Builder::new()
            .name("sound".into())
            .spawn(move || keeper.run(&inbox))?;
        Ok(Self { shared, orders })
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.order(Order::Quit);
    }
}

struct Keeper {
    shared: Arc<Shared>,
    orders: Sender<Order>,
    state: VoiceState,
    audio: Audio,
    microphone: Option<Stream>,
    speakers: Option<Stream>,
    /// Since when the microphone is off, if it was on before.
    off_since: Option<Instant>,
    /// What the user knows doesn't work.
    trouble: String,
}

impl Keeper {
    fn run(mut self, orders: &Receiver<Order>) {
        loop {
            let works = self.adjust();
            let order = match works {
                true => orders.recv().map_err(|_| RecvTimeoutError::Disconnected),
                false => orders.recv_timeout(RETRY),
            };
            match order {
                Ok(Order::State(state)) => self.state = state,
                Ok(Order::Audio(audio)) => {
                    // They're opened again as they're wanted now.
                    if audio.speakers != self.audio.speakers {
                        self.speakers = None;
                    }
                    if audio.microphone != self.audio.microphone
                        || audio.keep_noise != self.audio.keep_noise
                    {
                        self.close_microphone();
                        *self.shared.talker.lock().unwrap() = None;
                    }
                    self.audio = audio;
                }
                Ok(Order::Broken(side, e)) => {
                    debug!("{side:?}: {e}");
                    match side {
                        Side::Microphone => self.close_microphone(),
                        Side::Speakers => self.speakers = None,
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.close_microphone();
    }

    /// Opens what's needed, and closes what isn't. `false` if that doesn't work.
    fn adjust(&mut self) -> bool {
        let mut trouble = String::new();
        if self.state.deafened {
            self.speakers = None;
            self.shared.listener.lock().unwrap().forget_all();
        } else if self.speakers.is_none() {
            match self.open(Side::Speakers) {
                Ok(stream) => self.speakers = Some(stream),
                Err(e) => trouble = format!("{e:#}."),
            }
        }
        if self.state.muted || self.state.deafened {
            self.close_microphone();
        } else if self.microphone.is_none() {
            match self.open(Side::Microphone) {
                Ok(stream) => self.microphone = Some(stream),
                Err(e) => trouble = format!("{e:#}. Nobody can hear you."),
            }
        }
        let works = trouble.is_empty();
        if trouble != self.trouble {
            let _ = self.shared.events.send(Event::Trouble(trouble.clone()));
            self.trouble = trouble;
        }
        works
    }

    fn close_microphone(&mut self) {
        if self.microphone.take().is_none() {
            return;
        }
        // Nothing comes from it anymore.
        self.off_since = Some(Instant::now());
        if let Some(talker) = &mut *self.shared.talker.lock().unwrap() {
            talker.stop(|last| {
                send_soon(&self.shared.connection, last.encode(self.shared.me));
            });
        }
        let _ = self.shared.events.send(Event::Talks(self.shared.me, false));
    }

    fn open(&mut self, side: Side) -> Result<Stream> {
        let (id, what) = match side {
            Side::Microphone => (&self.audio.microphone, "microphone"),
            Side::Speakers => (&self.audio.speakers, "speakers"),
        };
        let device = find(side, id.as_deref())?;
        let stream = match side {
            Side::Microphone => self.record(&device),
            Side::Speakers => self.play(&device),
        };
        let stream = stream.and_then(|stream| {
            stream.play()?;
            Ok(stream)
        });
        stream.map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => {
                anyhow!("The system's privacy settings don't let koeyo use the {what}")
            }
            _ => anyhow!("The {what} can't be used: {e}"),
        })
    }

    fn play(&self, device: &Device) -> Result<Stream, cpal::Error> {
        let channels = device.default_output_config()?.channels();
        let config = StreamConfig {
            channels,
            sample_rate: RATE as u32,
            buffer_size: BufferSize::Default,
        };
        let shared = self.shared.clone();
        let (mut mono, mut stereo) = (Vec::new(), Vec::new());
        let play = move |out: &mut [f32], _: &_| {
            mono.resize(out.len() / usize::from(channels), 0.0);
            shared.listener.lock().unwrap().play(&mut mono);
            stereo.clear();
            stereo.extend(mono.iter().map(|sample| [*sample; CHANNELS]));
            if let Some(stream) = &*shared.stream.lock().unwrap() {
                let mut stream = stream.lock().unwrap();
                stream.play(&mut stereo);
                stream.played(stereo.len());
            }
            if let Some((_, music)) = &mut *shared.music.lock().unwrap() {
                music.play(&mut stereo);
                music.played(stereo.len());
            }
            let frames = out.chunks_exact_mut(channels.into());
            for ((frame, mono), stereo) in frames.zip(&mut mono).zip(&stereo) {
                let [left, right] = stereo.map(limit);
                // What both play is what the microphone hears.
                *mono = f32::midpoint(left, right);
                match frame {
                    [only] => *only = *mono,
                    // The others, if there are any, aren't in front.
                    [l, r, ..] => (*l, *r) = (left, right),
                    [] => {}
                }
            }
            let mut played = shared.played.lock().unwrap();
            played.extend(&mono);
            let over = played.len().saturating_sub(PLAYED);
            played.drain(..over);
        };
        device.build_output_stream(config, play, self.broken(Side::Speakers), None)
    }

    fn record(&mut self, device: &Device) -> Result<Stream, cpal::Error> {
        let default = device.default_input_config()?;
        // The system may be able to give what's needed. If not, Talker is.
        let wanted = self.record_at(device, default.channels(), RATE as u32);
        wanted.or_else(|_| self.record_at(device, default.channels(), default.sample_rate()))
    }

    fn record_at(
        &mut self,
        device: &Device,
        channels: u16,
        rate: u32,
    ) -> Result<Stream, cpal::Error> {
        let config = StreamConfig {
            channels,
            sample_rate: rate,
            buffer_size: BufferSize::Default,
        };
        let mut talker = self.shared.talker.lock().unwrap();
        if talker.as_ref().is_none_or(|t| t.rate() != rate) {
            *talker = Some(Talker::new(rate, !self.audio.keep_noise));
        }
        if let (Some(talker), Some(since)) = (&mut *talker, self.off_since.take()) {
            talker.skip(since.elapsed());
        }
        drop(talker);
        let shared = self.shared.clone();
        let mut block = [0.0; BLOCK];
        let mut talked = false;
        let record = move |samples: &[f32], _: &_| {
            let mut talker = shared.talker.lock().unwrap();
            let Some(talker) = &mut *talker else { return };
            loop {
                let mut played = shared.played.lock().unwrap();
                if played.len() < BLOCK {
                    break;
                }
                for (block, sample) in block.iter_mut().zip(played.drain(..BLOCK)) {
                    *block = sample;
                }
                drop(played);
                talker.played(&block);
            }
            let frames = samples.chunks_exact(channels.into());
            let mono = frames.map(|frame| frame.iter().sum::<f32>() / f32::from(channels));
            talker.hear(mono, |packet| {
                if shared.audience.load(Relaxed) {
                    send_soon(&shared.connection, packet.encode(shared.me));
                }
            });
            if talker.is_talking() != talked {
                talked = talker.is_talking();
                let _ = shared.events.send(Event::Talks(shared.me, talked));
            }
        };
        device.build_input_stream(config, record, self.broken(Side::Microphone), None)
    }

    fn broken(&self, side: Side) -> impl FnMut(cpal::Error) + Send + 'static {
        let orders = self.orders.clone();
        move |e| match e.kind() {
            // It goes on.
            ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied | ErrorKind::Xrun => {
                debug!("{side:?}: {e}");
            }
            _ => {
                let _ = orders.send(Order::Broken(side, e));
            }
        }
    }
}

/// A device by its id, or the system's choice.
fn find(side: Side, id: Option<&str>) -> Result<Device> {
    let host = cpal::default_host();
    let Some(id) = id else {
        return match side {
            Side::Microphone => host.default_input_device().context("There's no microphone"),
            Side::Speakers => host
                .default_output_device()
                .context("There are no speakers"),
        };
    };
    let device = id.parse::<DeviceId>().ok();
    let device = device.and_then(|id| host.device_by_id(&id));
    device.with_context(|| match side {
        Side::Microphone => "The microphone you chose isn't connected",
        Side::Speakers => "The speakers you chose aren't connected",
    })
}

/// The speakers with that id, or the system's choice.
pub fn speakers(id: Option<&str>) -> Result<Device> {
    find(Side::Speakers, id)
}

/// What the voice of those who talk is sent at, in kilobits per second.
pub const KBPS: u32 = talk::BITRATE / 1000;

/// The microphones, or the speakers, that there are: their ids and names. Takes a while.
pub fn devices(microphones: bool) -> Vec<(String, String)> {
    let host = cpal::default_host();
    let devices: Result<Vec<Device>, _> = match microphones {
        true => host.input_devices().map(Iterator::collect),
        false => host.output_devices().map(Iterator::collect),
    };
    let devices = devices.unwrap_or_else(|e| {
        warn!("can't look for devices: {e}");
        Vec::new()
    });
    let known = |device: Device| {
        let name = device.description().ok()?.name().to_owned();
        Some((device.id().ok()?.to_string(), name))
    };
    devices.into_iter().filter_map(known).collect()
}
