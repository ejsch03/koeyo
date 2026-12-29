//! Turns what the microphone hears into the packets to send: without the echo of what the
//! speakers play and without noise, as loud for everyone, and only while the user talks.

use bytes::Bytes;
use koeyo_common::voice::{FRAME, FRAME_TIME, MAX_OPUS, Packet, RATE};
use ropus::{Application, Bitrate, Channels, Encoder, InbandFec, Signal};
use sonora::{AudioProcessing, Config, StreamConfig, config::*};
use sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper as Detector;
use std::{collections::VecDeque, mem, time::Duration};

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

/// How much louder than the background it has to be for that, in dB. Steady noise passes for
/// speech now and then, but it isn't louder than itself.
const LOUDER: f32 = 6.0;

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
    /// Removes echo and noise.
    cleaning: AudioProcessing,
    /// Makes everyone as loud. It only gets what's sent, so it learns how loud the user is, and
    /// not what's left of an echo.
    leveling: AudioProcessing,
    /// How surely there's speech in what's heard, and in what's left of it after processing.
    detectors: [Detector; 2],
    /// How loud the background is, in dB, once there was some.
    background: Option<f32>,
    /// How loud the last block was before processing, in dB.
    level: f32,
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
        let suppression = NoiseSuppression {
            level: NoiseSuppressionLevel::High,
            ..Default::default()
        };
        let cleaning = Config {
            pipeline: pipeline.clone(),
            high_pass_filter: Some(Default::default()),
            echo_canceller: echoes.then(Default::default),
            noise_suppression: suppress_noise.then_some(suppression),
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
            leveling: processing(leveling, RATE as u32),
            detectors: [rate, RATE as u32]
                .map(|rate| Detector::new(sonora_simd::detect_backend(), rate as i32)),
            encoder,
            heard: Vec::new(),
            frame: Vec::with_capacity(FRAME),
            speech: Speech::No,
            background: None,
            level: NOTHING,
            held: VecDeque::new(),
            talking: None,
            time: 0,
        }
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
        self.frame.extend(block);
        self.speech = self.speech.max(self.look_for_speech(&block));
    }

    fn look_for_speech(&mut self, processed: &[f32; BLOCK]) -> Speech {
        // They want samples as 16-bit numbers.
        let larger = |sample: &f32| sample * 32768.0;
        let [before, after] = &mut self.detectors;
        let before = before.analyze(&self.heard.iter().map(larger).collect::<Vec<_>>());
        let after = after.analyze(&processed.each_ref().map(larger));

        let level = level(&self.heard);
        let mut louder = 0.0;
        if level > NOTHING {
            let background = self.background.get_or_insert(level);
            // It's what's there between words: what's less loud counts soon, what's louder
            // only if it stays.
            *background = match level < *background {
                true => *background + (level - *background) * 0.1,
                false => *background + 0.02,
            };
            louder = level - *background;
        }
        // Processing takes a bit of time, so it may be from the block before.
        let removed = level.min(self.level) - self::level(processed);
        self.level = level;
        if before.min(after) > TALKS && louder > LOUDER && removed < REMOVED {
            Speech::Yes
        } else if after > STILL_TALKS {
            Speech::Maybe
        } else {
            Speech::No
        }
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

    #[test]
    fn silence_and_noise_are_not_sent_at_any_rate() {
        for rate in [16_000, 44_100, 48_000, 96_000] {
            for seed in 1..=8 {
                let mut talker = Talker::new(rate, true, true);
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
