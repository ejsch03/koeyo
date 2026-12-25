//! What can be heard of what's shared: all that's played on this computer but what this program
//! plays (the others in the channel would hear themselves). That's so for a window, too, as the
//! desktop doesn't say which app's it is.
//!
//! PulseAudio's protocol is what PipeWire speaks as well. Everything that plays is recorded by
//! itself, before it's mixed with the rest, and mixed again here.

use crate::{capture::Target, lock};
use anyhow::{Context as _, Result, ensure};
use koeyo_common::{sound::CHANNELS, voice::RATE};
use pulseaudio::protocol::{self, Command, Prop, SubscriptionMask as Told};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, CString},
    io::{BufReader, Read as _},
    net::Shutdown,
    os::unix::{ffi::OsStrExt as _, net::UnixStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How often what plays is mixed.
const EVERY: Duration = Duration::from_millis(10);

/// How many samples each brings along before it's heard, as it comes a little irregularly...
const AHEAD: usize = samples(Duration::from_millis(20));

/// ...and how many at most: it would be heard ever later otherwise.
const MOST: usize = samples(Duration::from_millis(100));

/// How long to wait before trying again when recording fails.
const RETRY: Duration = Duration::from_secs(1);

/// How long a cookie is, which shows the sound server that one may use it.
const COOKIE: usize = 256;

/// How long the sound server gets to answer.
const ANSWER: Duration = Duration::from_secs(5);

/// How many samples there are in that time, left and right.
const fn samples(time: Duration) -> usize {
    time.as_millis() as usize * RATE / 1000 * CHANNELS
}

/// Recording what can be heard. It ends when this is dropped.
pub struct Recording {
    over: Arc<AtomicBool>,
}

impl Recording {
    /// Passes what can be heard to `hear`: samples from -1 to 1 at [`RATE`], left and right in
    /// turn. While nothing plays, there may be none.
    pub fn start(_target: Target, mut hear: impl FnMut(&[f32]) + Send + 'static) -> Result<Self> {
        let over = Arc::<AtomicBool>::default();
        let recording = Self { over: over.clone() };
        let is_over = move || over.load(Ordering::Relaxed);
        thread::Builder::new()
            .name("shared sound".into())
            .spawn(move || {
                let mut last = String::new();
                while !is_over() {
                    let Err(e) = record(&is_over, &mut hear) else {
                        return;
                    };
                    let why = format!("{e:#}");
                    if why != last {
                        tracing::warn!("can't record sound, trying again: {why}");
                        last = why;
                    }
                    thread::sleep(RETRY);
                }
            })?;
        Ok(recording)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

/// A connection to the sound server.
struct Server {
    socket: BufReader<UnixStream>,
    version: u16,
    /// The number of the last question.
    asked: u32,
}

impl Server {
    fn connect() -> Result<Self> {
        let path = pulseaudio::socket_path_from_env().context("there's no sound server")?;
        let socket = UnixStream::connect(path).context("the sound server isn't there")?;
        socket.set_read_timeout(Some(ANSWER))?;
        // Flatpaks can't see it and don't need it, but one of another length is turned down.
        let cookie = pulseaudio::cookie_path_from_env();
        let cookie = cookie.and_then(|path| std::fs::read(path).ok());
        let cookie = cookie.filter(|cookie| cookie.len() == COOKIE);
        let mut server = Self {
            socket: BufReader::new(socket),
            version: protocol::MAX_VERSION,
            asked: 0,
        };
        let auth = protocol::AuthParams {
            version: protocol::MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie: cookie.unwrap_or_else(|| vec![0; COOKIE]),
        };
        let auth: protocol::AuthReply = server.ask(&Command::Auth(auth))?;
        server.version = server.version.min(auth.version);
        let mut about = protocol::Props::new();
        about.set(Prop::ApplicationName, c"koeyo");
        let _: protocol::SetClientNameReply = server.ask(&Command::SetClientName(about))?;
        Ok(server)
    }

    fn tell(&mut self, what: &Command) -> Result<()> {
        self.asked += 1;
        let (socket, version) = (self.socket.get_mut(), self.version);
        protocol::write_command_message(socket, self.asked, what, version)?;
        Ok(())
    }

    fn ask<T: protocol::CommandReply>(&mut self, what: &Command) -> Result<T> {
        self.tell(what)?;
        Ok(protocol::read_reply_message(&mut self.socket, self.version)?.1)
    }
}

/// Ends a thread that reads from a connection when it's dropped.
struct Listening(UnixStream);

impl Drop for Listening {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// Something that plays.
struct Heard {
    waiting: Arc<Mutex<Waiting>>,
    _listening: Listening,
}

/// What was recorded of it, and wasn't mixed yet.
#[derive(Default)]
struct Waiting {
    samples: VecDeque<f32>,
    /// There was enough to begin with.
    began: bool,
    ended: bool,
}

impl Waiting {
    /// Adds what comes next to `mix`. Returns whether there was anything.
    fn mix(&mut self, mix: &mut [f32]) -> bool {
        self.began |= self.samples.len() >= AHEAD.max(mix.len());
        if !self.began {
            return false;
        }
        // It's behind.
        let late = self.samples.len().saturating_sub(MOST);
        self.samples
            .drain(..late.next_multiple_of(CHANNELS).min(self.samples.len()));
        // It paused, or comes late: there has to be enough again.
        self.began = self.samples.len() >= mix.len();
        let count = self.samples.len().min(mix.len());
        for (sum, sample) in mix.iter_mut().zip(self.samples.drain(..count)) {
            *sum += sample;
        }
        count > 0
    }
}

/// Records until it's over, which is the only way that it doesn't fail.
fn record(is_over: &impl Fn() -> bool, hear: &mut impl FnMut(&[f32])) -> Result<()> {
    let mut server = Server::connect()?;
    // Something else plays, or doesn't anymore.
    let changed = Arc::new(AtomicBool::new(true));
    let gone = Arc::<AtomicBool>::default();
    let _changes = listen_for_changes(changed.clone(), gone.clone())?;
    tracing::info!("recording sound");
    let mut heard = HashMap::<u32, Heard>::new();
    let mut mix = vec![0.0; samples(EVERY)];
    let mut next = Instant::now();
    while !is_over() {
        ensure!(!gone.load(Ordering::Relaxed), "the sound server is gone");
        if changed.swap(false, Ordering::Relaxed) {
            let all: protocol::SinkInputInfoList = server.ask(&Command::GetSinkInputInfoList)?;
            let all: Vec<_> = all
                .iter()
                .filter(|it| !is_own(&it.props))
                .map(|it| it.index)
                .collect();
            heard.retain(|index, _| all.contains(index));
            for index in all {
                if heard.contains_key(&index) {
                    continue;
                }
                match listen(index) {
                    Ok(new) => drop(heard.insert(index, new)),
                    // (It may be gone already.)
                    Err(e) => tracing::debug!(index, "can't record what plays: {e:#}"),
                }
            }
        }
        heard.retain(|_, it| !lock(&it.waiting).ended);
        mix.fill(0.0);
        let any = heard
            .values()
            .fold(false, |any, it| lock(&it.waiting).mix(&mut mix) | any);
        if any {
            mix.iter_mut()
                .for_each(|sample| *sample = sample.clamp(-1.0, 1.0));
            hear(&mix);
        }
        next += EVERY;
        let now = Instant::now();
        if now > next + 10 * EVERY {
            next = now; // the computer slept
        }
        thread::sleep(next.saturating_duration_since(now));
    }
    Ok(())
}

/// Whether koeyo plays it. It's either called that, or tells which program it's from: that's when
/// it plays through ALSA, as it does in Flatpaks. (There, others have the same number.)
fn is_own(about: &protocol::Props) -> bool {
    let is = |what, expected: &[u8]| {
        let it = about.get(what).unwrap_or_default();
        CStr::from_bytes_until_nul(it).map_or(it, CStr::to_bytes) == expected
    };
    let number = std::process::id().to_string();
    let program = std::env::current_exe().unwrap_or_default();
    let program = program.file_name().unwrap_or_default();
    is(
        Prop::ApplicationName,
        format!("cpal-pulseaudio-{number}").as_bytes(),
    ) || is(Prop::ApplicationProcessId, number.as_bytes())
        && is(Prop::ApplicationProcessBinary, program.as_bytes())
}

/// Has `changed` say that something else plays, and `gone` that nobody tells anymore.
fn listen_for_changes(changed: Arc<AtomicBool>, gone: Arc<AtomicBool>) -> Result<Listening> {
    let mut server = Server::connect()?;
    server.tell(&Command::Subscribe(Told::SINK_INPUT))?;
    protocol::read_ack_message(&mut server.socket)?;
    server.socket.get_ref().set_read_timeout(None)?;
    let listening = Listening(server.socket.get_ref().try_clone()?);
    thread::Builder::new()
        .name("sound changes".into())
        .spawn(move || {
            while protocol::read_command_message(&mut server.socket, server.version).is_ok() {
                changed.store(true, Ordering::Relaxed);
            }
            gone.store(true, Ordering::Relaxed);
        })?;
    Ok(listening)
}

/// Records one thing that plays.
fn listen(index: u32) -> Result<Heard> {
    let mut server = Server::connect()?;
    let spec = protocol::SampleSpec {
        format: protocol::SampleFormat::Float32Le,
        channels: CHANNELS as u8,
        sample_rate: RATE as u32,
    };
    let piece = (samples(EVERY) * size_of::<f32>()) as u32;
    let mut about = protocol::Props::new();
    about.set(Prop::MediaName, CString::new("A shared screen's sound")?);
    let params = protocol::RecordStreamParams {
        sample_spec: spec,
        channel_map: protocol::ChannelMap::stereo(),
        direct_on_input_index: Some(index),
        buffer_attr: protocol::stream::BufferAttr {
            fragment_size: piece,
            ..Default::default()
        },
        flags: protocol::stream::StreamFlags {
            adjust_latency: true,
            ..Default::default()
        },
        cvolume: Some(protocol::ChannelVolume::norm(CHANNELS as u8)),
        props: about,
        ..Default::default()
    };
    let made: protocol::CreateRecordStreamReply =
        server.ask(&Command::CreateRecordStream(params))?;
    ensure!(
        made.sample_spec.format == spec.format && made.sample_spec.channels == spec.channels,
        "the sound server records it as {:?}",
        made.sample_spec
    );
    server.socket.get_ref().set_read_timeout(None)?;
    let waiting = Arc::<Mutex<Waiting>>::default();
    let heard = Heard {
        waiting: waiting.clone(),
        _listening: Listening(server.socket.get_ref().try_clone()?),
    };
    thread::Builder::new()
        .name("one sound".into())
        .spawn(move || {
            if let Err(e) = receive(&mut server.socket, &waiting) {
                tracing::debug!(index, "it isn't recorded anymore: {e:#}");
            }
            lock(&waiting).ended = true;
        })?;
    Ok(heard)
}

/// Takes what comes, until it ends.
fn receive(socket: &mut BufReader<UnixStream>, waiting: &Mutex<Waiting>) -> Result<()> {
    /// What isn't sound goes by this channel.
    const TOLD: u32 = u32::MAX;
    /// More than that at once is nonsense.
    const LARGEST: u32 = 1 << 24;
    let mut bytes = Vec::new();
    loop {
        let about = protocol::read_descriptor(socket)?;
        ensure!(about.length <= LARGEST, "the sound server talks nonsense");
        bytes.resize(about.length as usize, 0);
        socket.read_exact(&mut bytes)?;
        if about.channel == TOLD {
            continue;
        }
        let new = bytes
            .as_chunks()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes));
        lock(waiting).samples.extend(new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_plays_is_mixed() {
        let mut waiting = Waiting::default();
        let mut mix = vec![0.25; samples(EVERY)];
        waiting.samples.extend(vec![0.5; samples(EVERY)]);
        assert!(!waiting.mix(&mut mix), "it isn't enough to begin with");
        waiting.samples.extend(vec![0.5; samples(EVERY)]);
        assert!(waiting.mix(&mut mix) && waiting.mix(&mut mix));
        assert!(mix.iter().all(|sample| *sample == 1.25));
        // It paused.
        assert!(!waiting.mix(&mut mix));
        waiting.samples.extend(vec![0.5; samples(EVERY)]);
        assert!(!waiting.mix(&mut mix));
        // It came far too fast.
        waiting.samples.extend(vec![0.5; 3 * MOST]);
        assert!(waiting.mix(&mut mix));
        assert_eq!(waiting.samples.len(), MOST - mix.len());
    }

    #[test]
    fn it_knows_itself() {
        let about = |all: &[(Prop, &str)]| {
            let mut about = protocol::Props::new();
            for (what, it) in all {
                about.set(what.clone(), CString::new(*it).unwrap());
            }
            about
        };
        let number = std::process::id().to_string();
        let program = std::env::current_exe().unwrap();
        let program = program.file_name().unwrap().to_str().unwrap();
        let name = format!("cpal-pulseaudio-{number}");
        assert!(is_own(&about(&[(Prop::ApplicationName, &name)])));
        let alsa = |number, program| {
            is_own(&about(&[
                (Prop::ApplicationName, "ALSA plug-in"),
                (Prop::ApplicationProcessId, number),
                (Prop::ApplicationProcessBinary, program),
            ]))
        };
        assert!(alsa(&number, program));
        assert!(!alsa(&number, "firefox") && !alsa("1", program));
        assert!(!is_own(&about(&[])));
    }

    /// Needs a sound server, and something that plays, which isn't koeyo.
    #[test]
    #[ignore = "it takes something that plays"]
    fn it_hears_what_plays() {
        let heard = Arc::<Mutex<Vec<f32>>>::default();
        let to = heard.clone();
        let hear = move |samples: &[f32]| lock(&to).extend(samples);
        let recording = Recording::start(Target::Screen(0), hear).unwrap();
        thread::sleep(Duration::from_secs(3));
        drop(recording);
        let heard = lock(&heard);
        let loudest = heard
            .iter()
            .fold(0.0_f32, |most, sample| most.max(sample.abs()));
        let time = heard.len() as f64 / (RATE * CHANNELS) as f64;
        eprintln!("{time:.2} s, at most {loudest}");
        assert!(time > 2.5 && loudest > 0.01);
    }
}
