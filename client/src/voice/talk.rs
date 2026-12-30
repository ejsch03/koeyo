//! Turns what the microphone hears into the packets to send: without the echo of what the
//! speakers play and without noise, as loud for everyone, and only while the user talks.

use bytes::Bytes;
use koeyo_common::{
    time::Instant,
    voice::{FRAME, FRAME_TIME, MAX_OPUS, Packet, RATE},
};
use koeyo_noise::Denoiser;
use ropus::{Application, Bitrate, Channels, Encoder, InbandFec, Signal};
use sonora::{AudioProcessing, Config, StreamConfig, config::*};
use sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper as Detector;
use std::{collections::VecDeque, iter, mem, time::Duration};
use tracing::{debug, warn};

/// What's worked on at once: 10 ms.
pub const BLOCK: usize = RATE / 100;

/// Bits per second, while the user talks.
pub const BITRATE: u32 = 48_000;

/// The share of packets that may get lost, and still be made up for by those after them. It
/// costs some quality when none are.
const EXPECTED_LOSS: u8 = 10;

/// How sure it has to be that the user talks, and that they still do.
const TALKS: f32 = 0.5;
const STILL_TALKS: f32 = 0.3;

/// How much louder than the background it has to be for that, in dB, if there's no [`Denoiser`].
/// Steady noise passes for speech now and then, but it isn't louder than itself.
const LOUDER: f32 = 6.0;

/// If there is one: how much louder the voice has to be than all else was, in dB, and that of
/// someone who talks already.
const CLEAR: f32 = 0.0;
const STILL_CLEAR: f32 = -6.0;

/// The [`Denoiser`] rests while the user doesn't talk, since it's most of the work: from so many
/// blocks after the last that was louder than the background by that, in dB.
const WAKES: f32 = 4.0;
const AWAKE: u32 = 200;

/// How many blocks it's looked at whether a [`Denoiser`] is fast enough, and the share of the time
/// that they last that it may take.
const TRIED: u32 = 200;
const TOO_SLOW: f32 = 0.5;

/// How much quieter it may get by removing echo and noise, in dB. If it's more, it was mostly
/// those, and not the user.
const REMOVED: f32 = 15.0;

/// What's less loud than this, in dB, is no background: the microphone is turned off.
const NOTHING: f32 = -100.0;

/// How many packets are sent after that, so words aren't cut short.
const AFTER: u32 = 15;

/// How many from before that are sent too: it takes a while to be sure.
const BEFORE: usize = 6;

/// Whether there's speech in something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Speech {
    No,
    /// If there was some just before.
    Maybe,
    Yes,
}

pub struct Talker {
    /// The microphone's samples per second.
    rate: u32,
    /// Removes echo, and noise if there's no denoiser: only steady noise, as that of a fan.
    cleaning: AudioProcessing,
    /// Leaves only the voice.
    denoiser: Option<Denoiser>,
    /// For how many blocks it doesn't rest yet, and for how many it did.
    awake: u32,
    rested: usize,
    /// How long it took for how many blocks.
    took: (Duration, u32),
    /// Whether noise is to be removed at all.
    suppress_noise: bool,
    /// Makes everyone as loud. It only gets what's sent, so it learns how loud the user is, and
    /// not what's left of an echo.
    leveling: AudioProcessing,
    /// How surely there's speech in what's heard, and in what's left of it after processing.
    detectors: [Detector; 2],
    /// How loud the background is, in dB, once there was some.
    background: Option<f32>,
    /// How loud the last blocks were before processing, in dB.
    levels: [f32; 3],
    encoder: Encoder,
    /// What's heard, until it's a block.
    heard: Vec<f32>,
    /// What's left of it after processing, until it's a packet's worth.
    frame: Vec<f32>,
    /// Whether the user talks in it.
    speech: Speech,
    /// The last frames that weren't sent.
    held: VecDeque<Vec<f32>>,
    /// While the user talks, how many more packets are sent if they say nothing.
    talking: Option<u32>,
    /// The frame's time.
    time: u16,
}

impl Talker {
    /// For a microphone with that many samples per second. It `echoes` if it hears what the
    /// speakers play.
    pub fn new(rate: u32, suppress_noise: bool, echoes: bool) -> Self {
        let pipeline = Pipeline {
            maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
            ..Default::default()
        };
        let cleaning = Config {
            pipeline: pipeline.clone(),
            high_pass_filter: Some(Default::default()),
            echo_canceller: echoes.then(Default::default),
            noise_suppression: suppress_noise.then(suppression),
            ..Default::default()
        };
        let gain = GainController2 {
            adaptive_digital: Some(Default::default()),
            ..Default::default()
        };
        let leveling = Config {
            pipeline,
            gain_controller2: Some(gain),
            ..Default::default()
        };
        let speakers = StreamConfig::new(RATE as u32, 1);
        let processing = |config, rate| {
            AudioProcessing::builder()
                .config(config)
                .capture_config(StreamConfig::new(rate, 1))
                .render_config(speakers)
                .build()
        };
        let encoder = Encoder::builder(RATE as u32, Channels::Mono, Application::Voip)
            .bitrate(Bitrate::try_bits(BITRATE).expect("Opus has this bitrate"))
            .complexity(10)
            .signal(Signal::Voice)
            .packet_loss_perc(EXPECTED_LOSS)
            .inband_fec(InbandFec::Enabled)
            .build()
            .expect("these settings go together");
        Self {
            rate,
            cleaning: processing(cleaning, rate),
            denoiser: None,
            awake: AWAKE,
            rested: 0,
            took: Default::default(),
            suppress_noise,
            leveling: processing(leveling, RATE as u32),
            detectors: [rate, RATE as u32]
                .map(|rate| Detector::new(sonora_simd::detect_backend(), rate as i32)),
            encoder,
            heard: Vec::new(),
            frame: Vec::with_capacity(FRAME),
            speech: Speech::No,
            background: None,
            levels: [NOTHING; 3],
            held: VecDeque::new(),
            talking: None,
            time: 0,
        }
    }

    /// Has a [`Denoiser`] with these weights remove the noise from now on, if it's to be removed.
    pub fn learn(&mut self, weights: &[u8]) {
        if !self.suppress_noise {
            return;
        }
        self.denoiser = Denoiser::new(weights);
        match self.denoiser {
            Some(_) => self.suppress_steady_noise(false),
            None => warn!("these aren't the weights that tell voices from noise"),
        }
    }

    fn suppress_steady_noise(&mut self, suppress: bool) {
        let config = Config {
            noise_suppression: suppress.then(suppression),
            ..self.cleaning.config().clone()
        };
        self.cleaning.apply_config(config);
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn is_talking(&self) -> bool {
        self.talking.is_some()
    }

    /// Takes a [`BLOCK`] that the speakers play, so it can be told from what the user says.
    /// What's below about -50 dB is taken for silence; voices come leveled, so they're louder.
    pub fn played(&mut self, block: &[f32]) {
        let mut unused = [0.0; BLOCK];
        let done = self
            .cleaning
            .process_render_f32(&[block], &mut [&mut unused]);
        debug_assert!(done.is_ok(), "{done:?}");
    }

    /// Takes what the microphone hears, and gives what's to be sent.
    pub fn hear(&mut self, samples: impl IntoIterator<Item = f32>, mut send: impl FnMut(Packet)) {
        for sample in samples {
            self.heard.push(sample);
            if self.heard.len() == self.rate as usize / 100 {
                self.process();
                self.heard.clear();
                if self.frame.len() == FRAME {
                    self.finish(&mut send);
                }
            }
        }
    }

    fn process(&mut self) {
        let input = StreamConfig::new(self.rate, 1);
        let output = StreamConfig::new(RATE as u32, 1);
        let mut block = [0.0; BLOCK];
        let done = self.cleaning.process_capture_f32_with_config(
            &[&self.heard],
            &input,
            &output,
            &mut [&mut block],
        );
        debug_assert!(done.is_ok(), "{done:?}");
        let level = level(&self.heard);
        self.levels.rotate_left(1);
        self.levels[2] = level;
        let louder = self.louder_than_background(level);
        let speech = match self.denoiser {
            Some(_) => self.leave_voice(&mut block, louder),
            None => self.look_for_speech(&block, louder),
        };
        self.frame.extend(block);
        self.speech = self.speech.max(speech);
    }

    /// By how many dB this level is louder than the background.
    fn louder_than_background(&mut self, level: f32) -> f32 {
        if level <= NOTHING {
            return 0.0;
        }
        let background = self.background.get_or_insert(level);
        // It's what's there between words: what's less loud counts soon, what's louder only if it
        // stays.
        *background = match level < *background {
            true => *background + (level - *background) * 0.1,
            false => *background + 0.02,
        };
        level - *background
    }

    /// Has the denoiser leave only the voice in a block, and tells whether there's one. (While it
    /// rests, there's none, and the block stays as it is.)
    fn leave_voice(&mut self, block: &mut [f32; BLOCK], louder: f32) -> Speech {
        let Some(denoiser) = &mut self.denoiser else {
            return Speech::No;
        };
        let start = Instant::now();
        if louder > WAKES || self.talking.is_some() {
            self.awake = AWAKE;
        }
        if self.awake == 0 {
            self.rested += 1;
            return Speech::No;
        }
        self.awake -= 1;
        self.took.1 += 1;
        if self.rested > 0 {
            // What was held back meanwhile may be sent yet.
            let held = self.held.iter_mut().chain(iter::once(&mut self.frame));
            let held: Vec<_> = held.flat_map(|f| f.as_chunks_mut().0).collect();
            let already = held.len().saturating_sub(self.rested);
            for block in held.into_iter().skip(already) {
                denoiser.process(block, false);
                self.detectors[1].analyze(&block.each_ref().map(larger));
                self.took.1 += 1;
            }
            self.rested = 0;
        }
        let clearness = denoiser.process(block, self.talking.is_some());
        self.took.0 += start.elapsed();
        if self.took.1 >= TRIED {
            let (took, blocks) = mem::take(&mut self.took);
            let share = took.as_secs_f32() / (blocks as f32 * 0.01);
            debug!("telling the voice from noise takes {:.1} %", share * 100.0);
            if share > TOO_SLOW {
                warn!("this device is too slow to tell voices from noise: only steady noise goes");
                self.denoiser = None;
                self.suppress_steady_noise(true);
            }
        }

        let sure = self.detectors[1].analyze(&block.each_ref().map(larger));
        if sure > TALKS && clearness > CLEAR && self.removed(block) < REMOVED {
            Speech::Yes
        } else if sure > STILL_TALKS && clearness > STILL_CLEAR {
            Speech::Maybe
        } else {
            Speech::No
        }
    }

    /// Whether the user talks in a block that may still have noise in it.
    fn look_for_speech(&mut self, block: &[f32; BLOCK], louder: f32) -> Speech {
        let [before, after] = &mut self.detectors;
        let before = before.analyze(&self.heard.iter().map(larger).collect::<Vec<_>>());
        let after = after.analyze(&block.each_ref().map(larger));
        if before.min(after) > TALKS && louder > LOUDER && self.removed(block) < REMOVED {
            Speech::Yes
        } else if after > STILL_TALKS {
            Speech::Maybe
        } else {
            Speech::No
        }
    }

    /// How much quieter a block got by processing, in dB. (That takes a bit of time, so it may be
    /// from the blocks before.)
    fn removed(&self, block: &[f32; BLOCK]) -> f32 {
        self.levels.into_iter().fold(0.0, f32::min) - level(block)
    }

    /// Sends the frame, or keeps it if the user doesn't talk.
    fn finish(&mut self, send: &mut impl FnMut(Packet)) {
        let frame = mem::replace(&mut self.frame, Vec::with_capacity(FRAME));
        let speech = mem::replace(&mut self.speech, Speech::No);
        let before = self.talking;
        self.talking = match before {
            None => (speech == Speech::Yes).then_some(AFTER),
            Some(_) if speech >= Speech::Maybe => Some(AFTER),
            Some(left) => left.checked_sub(1),
        };
        match (before, self.talking) {
            (None, None) => {
                if self.held.len() == BEFORE {
                    self.held.pop_front();
                }
                self.held.push_back(frame);
            }
            (_, now) => {
                // There's only something held when it wasn't sent before.
                let held = mem::take(&mut self.held);
                let first = self.time.wrapping_sub(held.len() as u16);
                for (i, frame) in (0..).zip(&held) {
                    send(Packet {
                        time: first.wrapping_add(i),
                        last: false,
                        held: true,
                        opus: self.encode(frame),
                    });
                }
                send(Packet {
                    time: self.time,
                    last: now.is_none(),
                    held: false,
                    opus: self.encode(&frame),
                });
            }
        }
        self.time = self.time.wrapping_add(1);
    }

    fn encode(&mut self, frame: &[f32]) -> Bytes {
        let mut leveled = [0.0; FRAME];
        for (block, leveled) in frame.chunks(BLOCK).zip(leveled.chunks_mut(BLOCK)) {
            let done = self.leveling.process_capture_f32(&[block], &mut [leveled]);
            debug_assert!(done.is_ok(), "{done:?}");
        }
        let mut opus = [0; MAX_OPUS];
        let length = self.encoder.encode_float(&leveled, &mut opus);
        debug_assert!(length.is_ok(), "{length:?}");
        Bytes::copy_from_slice(&opus[..length.unwrap_or(0)])
    }

    /// The microphone is turned off.
    pub fn stop(&mut self, send: impl FnOnce(Packet)) {
        self.heard.clear();
        self.frame.clear();
        self.held.clear();
        self.speech = Speech::No;
        if self.talking.take().is_some() {
            send(Packet {
                time: self.time,
                last: true,
                held: false,
                opus: Bytes::new(),
            });
        }
    }

    /// It was off for that long.
    pub fn skip(&mut self, off: Duration) {
        let frames = off.as_millis() / FRAME_TIME.as_millis();
        self.time = self.time.wrapping_add(frames as u16);
    }
}

fn suppression() -> NoiseSuppression {
    NoiseSuppression {
        level: NoiseSuppressionLevel::High,
        ..Default::default()
    }
}

/// The detectors want samples as 16-bit numbers.
fn larger(sample: &f32) -> f32 {
    sample * 32768.0
}

/// How loud something is, in dB: 0 is as loud as it can be.
fn level(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    10.0 * power.max(1e-12).log10()
}

#[cfg(test)]
mod tests {
    use super::{Speech::*, *};

    /// The time and flags of what's sent for frames with or without speech.
    fn send(talker: &mut Talker, frames: &[Speech]) -> Vec<(u16, bool, bool)> {
        let mut sent = Vec::new();
        for speech in frames {
            talker.frame = vec![0.0; FRAME];
            talker.speech = *speech;
            talker.finish(&mut |p: Packet| sent.push((p.time, p.last, p.held)));
        }
        sent
    }

    #[test]
    fn only_talking_is_sent_from_a_bit_before_until_a_bit_after() {
        let mut talker = Talker::new(48_000, true, true);
        assert_eq!(
            send(&mut talker, &[No, Maybe, Maybe, No, No, Maybe, No, No]),
            []
        );
        let start = send(&mut talker, &[Yes]);
        let held = |time| (time, false, true);
        let expected: Vec<_> = (2..8).map(held).chain([(8, false, false)]).collect();
        assert_eq!(start, expected);

        // What's less sure is enough to go on.
        assert_eq!(send(&mut talker, &[No, Maybe]).len(), 2);
        let end = send(&mut talker, &[No; 30]);
        assert_eq!(end.len(), AFTER as usize + 1);
        assert_eq!(end.last(), Some(&(26, true, false)));
        assert!(!talker.is_talking());
        assert!(end[..AFTER as usize].iter().all(|(_, last, _)| !last));
    }

    #[test]
    fn turning_off_ends_what_is_said() {
        let mut talker = Talker::new(48_000, true, true);
        talker.stop(|p| panic!("{p:?}"));
        assert_eq!(send(&mut talker, &[Yes, Yes]).len(), 2);
        let mut end = None;
        talker.stop(|packet| end = Some(packet));
        let end = end.unwrap();
        assert!(end.last && end.opus.is_empty());
        talker.skip(Duration::from_secs(1));
        assert_eq!(send(&mut talker, &[Yes]), [(52, false, false)]);
    }

    /// One that has a denoiser.
    fn learned(rate: u32) -> Talker {
        let mut talker = Talker::new(rate, true, true);
        talker.learn(koeyo_noise::WEIGHTS);
        assert!(talker.denoiser.is_some());
        talker
    }

    fn hiss(loud: f32) -> impl Iterator<Item = f32> {
        let mut random = 1_u32;
        iter::repeat_with(move || {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((random >> 8) as f32 / (1 << 24) as f32 - 0.5) * loud
        })
    }

    /// Something like a voice, that says two vowels each second. (At 48 kHz.)
    fn voice() -> impl Iterator<Item = f32> {
        (0..).map(|i| {
            let time = f64::from(i) / RATE as f64;
            let wave = |times: f64| (std::f64::consts::TAU * times * time).sin();
            let near = |at: f64, by: f64| (-(at / by).powi(2)).exp();
            let vowel = 0.5 + 0.5 * wave(0.7);
            let tones = (1..30).map(|k| {
                let k = f64::from(k);
                // (It goes up and down a bit.)
                let turns = 130.0 * time - 3.0 * (std::f64::consts::TAU * 1.3 * time).cos();
                let at = k * (130.0 + 25.0 * wave(1.3));
                let loud = near(at - (400.0 + 400.0 * vowel), 150.0)
                    + 0.5 * near(at - (1900.0 - 700.0 * vowel), 200.0)
                    + 0.25 * near(at - 2700.0, 300.0)
                    + 0.05 / k;
                (std::f64::consts::TAU * k * turns).sin() * loud
            });
            (tones.sum::<f64>() * wave(2.0).max(0.0).sqrt() * 0.05) as f32
        })
    }

    /// The times of what's sent.
    fn say(talker: &mut Talker, samples: impl Iterator<Item = f32>) -> Vec<u16> {
        let mut sent = Vec::new();
        talker.hear(samples, |packet| sent.push(packet.time));
        sent
    }

    #[test]
    fn the_denoiser_rests_until_the_user_talks() {
        let second = RATE;
        let mut talker = learned(48_000);
        // (With something to learn first how loud the background is.)
        assert!(say(&mut talker, hiss(0.001).take(4 * second)).is_empty());
        assert_eq!(talker.awake, 0);
        assert!(talker.rested > 50, "{}", talker.rested);

        // It catches up on what was held back, and nothing is missing of the beginning.
        let voice = voice().zip(hiss(0.001)).map(|(voice, hiss)| voice + hiss);
        let sent = say(&mut talker, voice.take(2 * second));
        assert_eq!(talker.rested, 0);
        assert!(sent[0] <= 200, "{sent:?}");
        assert!(sent.len() >= 95, "{sent:?}");
        assert!(sent.windows(2).all(|two| two[0] + 1 == two[1]), "{sent:?}");

        assert!(say(&mut talker, hiss(0.001).take(4 * second)).len() < 30);
        assert_eq!(talker.awake, 0);
    }

    #[test]
    fn knocking_is_not_sent() {
        // Ten times in five seconds, and loud.
        let knocks = hiss(1.0).take(5 * RATE).enumerate().map(|(i, hiss)| {
            let since = (i % (RATE / 2)) as f32 / RATE as f32;
            hiss * (0.0003 + 0.5 * (-since * 150.0).exp())
        });
        assert!(say(&mut learned(48_000), knocks).is_empty());
    }

    #[test]
    fn what_is_too_slow_does_not_stay() {
        let mut talker = learned(48_000);
        talker.took = (Duration::from_millis(900), TRIED - 1);
        say(&mut talker, hiss(0.01).take(BLOCK));
        assert!(talker.denoiser.is_some());
        talker.took = (Duration::from_secs(2), TRIED - 1);
        say(&mut talker, hiss(0.01).take(BLOCK));
        assert!(talker.denoiser.is_none());
        assert!(talker.cleaning.config().noise_suppression.is_some());
        let sent = say(&mut talker, voice().take(2 * RATE));
        assert!(sent.len() >= 80, "{sent:?}");
    }

    #[test]
    fn noise_stays_if_that_is_wanted() {
        let mut talker = Talker::new(48_000, false, true);
        talker.learn(koeyo_noise::WEIGHTS);
        assert!(talker.denoiser.is_none());
        assert!(talker.cleaning.config().noise_suppression.is_none());
    }

    #[test]
    fn silence_and_noise_are_not_sent_at_any_rate() {
        for rate in [16_000, 44_100, 48_000, 96_000] {
            for seed in 1..=8 {
                // (Every second has a denoiser.)
                let mut talker = match seed % 2 {
                    0 => learned(rate),
                    _ => Talker::new(rate, true, true),
                };
                let mut random: u32 = seed;
                let hiss = (0..rate * 4).map(|i| {
                    random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let hiss = (random >> 8) as f32 / (1 << 24) as f32 - 0.5;
                    // Not from the start, so it has to be learned first.
                    if i < rate / 2 { 0.0 } else { hiss * 0.01 }
                });
                talker.hear(hiss, |packet| panic!("at {rate}: {packet:?}"));
                assert_eq!(talker.time, 200, "{rate}");
            }
        }
    }
}
