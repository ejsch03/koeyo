//! Leaves only the voice of what a microphone hears: no keyboard, dog or fan, nor whatever else is
//! no speech.
//!
//! A neural network tells them apart: [DeepFilterNet3](https://github.com/Rikorose/DeepFilterNet)
//! by Hendrik Schröter and others, in the variant that waits for nothing. (It comes with its
//! weights, under the MIT license: see `LICENSE-DeepFilterNet`.) What runs it is written for koeyo.
//! It's a [`BLOCK`] late, and takes a few percent of one processor core.

mod math;
mod network;
mod weights;

use network::{BANDS, LOWER, MOMENTS, Network, Said};
use sonora_fft::pffft::{FftType, Pffft, PffftBuffer};
use std::f32::consts::PI;

/// Samples per second.
pub const RATE: usize = 48_000;

/// What's worked on at once: 10 ms.
pub const BLOCK: usize = RATE / 100;

/// What's looked at each time: this block, and the one before.
const WINDOW: usize = 2 * BLOCK;

/// The frequencies in it, 50 Hz apart.
const FREQUENCIES: usize = WINDOW / 2 + 1;

/// How many frequencies there are in each band: more where ears tell them apart less.
const IN_BAND: [usize; BANDS] = [
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 5, 5, 7, 7, 8, 10, 12, 13, 15, 18, 20, 24, 28, 31, 37,
    42, 50, 56, 67,
];

/// How fast it gets used to how loud each frequency is: within a second.
const NEWER: f32 = 0.01;

/// How loud the loudest of speech was in what the network learned from, in dB.
const USUAL: f32 = -20.0;

/// How much louder or less loud it may get to see something, in dB.
const LOUDER: f32 = 40.0;
const QUIETER: f32 = -12.0;

/// How loud the network takes a band for that has nothing in it, in dB.
const SILENT: f32 = -100.0;

/// How fast it's forgotten that something was loud, in dB for each block.
const FORGOTTEN: f32 = 0.02;

/// How clear a voice has to be at least, in dB, for it to be looked at how it sounds, if nobody
/// talks yet. It takes that long to be sure of one, so nothing is missing then.
const UNLIKELY: f32 = -8.0;

/// For how many blocks it has to have been less clear before: a second. What the network remembers
/// of how things sound still holds then; after a knock, for example, it wouldn't.
const STEADY: u32 = 100;

/// After that many blocks of nothing at all, there's nothing to work on.
const NOTHING: u32 = 10;

/// What the network learned. (A page fetches it once it's needed, rather than having it in it.)
#[cfg(not(target_arch = "wasm32"))]
pub const WEIGHTS: &[u8] = include_bytes!("weights.bin");

type Complex = [f32; 2];

pub struct Denoiser {
    network: Network,
    said: Box<Said>,
    fft: Pffft,
    samples: PffftBuffer,
    spectrum: PffftBuffer,
    window: [f32; WINDOW],
    /// The block before.
    before: [f32; BLOCK],
    /// What the last blocks looked like, the newest at the end.
    past: [Box<[Complex; FREQUENCIES]>; MOMENTS],
    /// The second half of what was made of the block before.
    rest: [f32; BLOCK],
    /// How loud the bands are most of the time, in dB, and the lower frequencies.
    usual_bands: [f32; BANDS],
    usual_lower: [f32; LOWER],
    /// How loud the loudest was lately, in dB: most likely, that's the user's voice.
    loudest: f32,
    /// How much louder the network got to see everything, in dB, once it did.
    louder: Option<f32>,
    /// How many blocks had nothing in them.
    nothing: u32,
    /// How many had nothing like a voice in them.
    unlikely: u32,
}

impl Denoiser {
    /// `None` if these aren't its weights.
    pub fn new(weights: &[u8]) -> Option<Self> {
        let fft = Pffft::new(WINDOW, FftType::Real);
        let between = |from: f32, to: f32, at: usize, of: usize| {
            from + (to - from) * at as f32 / (of - 1) as f32
        };
        Some(Self {
            network: Network::new(weights)?,
            said: Box::new(Said {
                bands: [0.0; BANDS],
                lower: [[[0.0; 2]; MOMENTS]; LOWER],
                clearness: 0.0,
            }),
            samples: fft.create_buffer(),
            spectrum: fft.create_buffer(),
            fft,
            window: std::array::from_fn(|i| {
                let half = (PI * (i as f32 + 0.5) / WINDOW as f32).sin();
                (PI / 2.0 * half * half).sin()
            }),
            before: [0.0; BLOCK],
            past: std::array::from_fn(|_| Box::new([[0.0; 2]; FREQUENCIES])),
            rest: [0.0; BLOCK],
            // (What the network's authors begin with.)
            usual_bands: std::array::from_fn(|i| between(-60.0, -90.0, i, BANDS)),
            usual_lower: std::array::from_fn(|i| between(0.001, 0.0001, i, LOWER)),
            loudest: USUAL - LOUDER,
            louder: None,
            nothing: 0,
            unlikely: 0,
        })
    }

    /// Takes a block, and leaves the voice of the one before. Returns how much louder that is than
    /// all else was, in dB, from -15 to 35: as far as the network can tell. If the user isn't
    /// `talking` yet, it's less work once there's been nothing like a voice for a while: then nothing
    /// is left.
    pub fn process(&mut self, block: &mut [f32; BLOCK], talking: bool) -> f32 {
        // (What's no number would stay in the network for good.)
        for sample in block.iter_mut().filter(|sample| !sample.is_finite()) {
            *sample = 0.0;
        }
        self.nothing = match block.iter().all(|sample| *sample == 0.0) {
            true => self.nothing.saturating_add(1),
            false => 0,
        };
        if self.nothing > NOTHING {
            return -15.0;
        }

        let power = block.iter().map(|sample| sample * sample).sum::<f32>() / BLOCK as f32;
        self.loudest = (self.loudest - FORGOTTEN).max(10.0 * power.max(1e-12).log10());

        let samples = self.samples.as_mut_slice();
        for (i, sample) in self.before.iter().chain(&*block).enumerate() {
            samples[i] = sample * self.window[i];
        }
        self.before = *block;
        self.fft.forward(&self.samples, &mut self.spectrum, true);
        self.past.rotate_left(1);
        let now = &mut self.past[MOMENTS - 1];
        let numbers = self.spectrum.as_slice().as_chunks().0;
        for (now, number) in now.iter_mut().zip(numbers) {
            *now = number.map(|part| part / WINDOW as f32);
        }
        // (The first pair is the lowest and the highest frequency, which have one number each.)
        let [lowest, highest] = now[0];
        (now[0], now[FREQUENCIES - 1]) = ([lowest, 0.0], [highest, 0.0]);

        let least = match talking || self.unlikely < STEADY {
            true => f32::MIN,
            false => UNLIKELY,
        };
        let voice = match self.look(least) {
            true => self.voice_in_it(),
            false => [[0.0; 2]; FREQUENCIES],
        };
        self.unlikely = match self.said.clearness < UNLIKELY {
            true => self.unlikely.saturating_add(1),
            false => 0,
        };
        let spectrum = self.spectrum.as_mut_slice().as_chunks_mut().0;
        spectrum.copy_from_slice(&voice[..FREQUENCIES - 1]);
        spectrum[0] = [voice[0][0], voice[FREQUENCIES - 1][0]];
        self.fft.backward(&self.spectrum, &mut self.samples, true);
        let (first, second) = self.samples.as_slice().split_at(BLOCK);
        let window = self.window.split_at(BLOCK);
        for i in 0..BLOCK {
            block[i] = self.rest[i] + first[i] * window.0[i];
            self.rest[i] = second[i] * window.1[i];
        }
        self.said.clearness
    }

    /// Has the network look at the newest block. `false` if a voice is less clear than `least`.
    fn look(&mut self, least: f32) -> bool {
        // It only sees a voice well that's as loud as those it learned from. So it gets this one
        // as loud; what it says of it is right for what's really there. What it's used to changes
        // along, so to the network, it was always that loud.
        let times = |louder: f32| 10.0_f32.powf(louder / 20.0);
        let louder = (USUAL - self.loudest).clamp(QUIETER, LOUDER);
        let change = louder - self.louder.replace(louder).unwrap_or(louder);
        for usual in &mut self.usual_bands {
            *usual = (*usual + change).max(SILENT);
        }
        for usual in &mut self.usual_lower {
            *usual *= times(change);
        }
        let louder = times(louder);
        let now = &self.past[MOMENTS - 1];

        let mut bands = [0.0; BANDS];
        let mut left = &now[..];
        for (i, band) in bands.iter_mut().enumerate() {
            let (in_it, after) = left.split_at(IN_BAND[i]);
            left = after;
            let power: f32 = in_it.iter().map(|[a, b]| a * a + b * b).sum();
            let power = power / in_it.len() as f32 * louder * louder;
            let loud = 10.0 * (power + 10.0_f32.powf(SILENT / 10.0)).log10();
            let usual = &mut self.usual_bands[i];
            *usual += (loud - *usual) * NEWER;
            *band = (loud - *usual) / 40.0;
        }
        let mut lower = [[0.0; 2]; LOWER];
        for (i, lower) in lower.iter_mut().enumerate() {
            let [a, b] = now[i].map(|part| part * louder);
            let usual = &mut self.usual_lower[i];
            *usual += ((a * a + b * b).sqrt() - *usual) * NEWER;
            let scale = 1.0 / usual.max(1e-12).sqrt();
            *lower = [a * scale, b * scale];
        }
        self.network.step(&bands, &lower, least, &mut self.said)
    }

    /// What's left of the newest block by what the network said.
    fn voice_in_it(&self) -> [Complex; FREQUENCIES] {
        let mut voice = [[0.0; 2]; FREQUENCIES];
        for (i, voice) in voice[..LOWER].iter_mut().enumerate() {
            for (past, [c, d]) in self.past.iter().zip(self.said.lower[i]) {
                let [a, b] = past[i];
                voice[0] += a * c - b * d;
                voice[1] += a * d + b * c;
            }
        }
        let shares = self.said.bands.iter().zip(IN_BAND);
        let shares = shares.flat_map(|(share, count)| std::iter::repeat_n(share, count));
        let above = voice.iter_mut().zip(&*self.past[MOMENTS - 1]).zip(shares);
        for ((voice, now), share) in above.skip(LOWER) {
            *voice = now.map(|part| part * share);
        }
        voice
    }
}

#[cfg(test)]
mod tests {
    use super::{math::Speed, *};

    /// Three seconds of hiss.
    fn hiss() -> impl Iterator<Item = f32> {
        let mut random = 1_u32;
        (0..RATE * 3).map(move |_| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((random >> 8) as f32 / (1 << 24) as f32 - 0.5) * 0.03
        })
    }

    /// As much of something like a voice: vowels, two each second.
    fn voice() -> impl Iterator<Item = f32> {
        let mut turns = 0.0;
        (0..RATE * 3).map(move |i| {
            let time = i as f64 / RATE as f64;
            let wave = |times: f64| (2.0 * std::f64::consts::PI * times * time).sin();
            let pitch = 130.0 + 25.0 * wave(1.3);
            turns += pitch / RATE as f64;
            let vowel = 0.5 + 0.5 * wave(0.7);
            let near = |at: f64, by: f64| (-((at) / by).powi(2)).exp();
            let tones = (1..30).map(|k| {
                let k = f64::from(k);
                let at = k * pitch;
                let loud = near(at - (400.0 + 400.0 * vowel), 150.0)
                    + 0.5 * near(at - (1900.0 - 700.0 * vowel), 200.0)
                    + 0.25 * near(at - 2700.0, 300.0)
                    + 0.05 / k;
                (2.0 * std::f64::consts::PI * k * turns).sin() * loud
            });
            (tones.sum::<f64>() * wave(2.0).max(0.0).sqrt() * 0.05) as f32
        })
    }

    fn loud(samples: &[f32]) -> f32 {
        let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
        10.0 * power.max(1e-12).log10()
    }

    /// What's left of it.
    fn denoise(samples: impl Iterator<Item = f32>) -> Vec<f32> {
        let mut denoiser = Denoiser::new(WEIGHTS).unwrap();
        let mut samples: Vec<_> = samples.collect();
        for block in samples.as_chunks_mut().0 {
            denoiser.process(block, true);
        }
        samples
    }

    #[test]
    fn it_does_what_the_original_does() {
        // How loud every 20th block is that the authors' own network leaves (with all of its
        // weights, in ONNX Runtime), and how clear it says that the voice is.
        const LOUD: [f32; 15] = [
            -29.7, -72.9, -25.8, -72.0, -82.5, -27.8, -79.5, -27.0, -72.2, -82.5, -25.8, -82.7,
            -28.5, -69.7, -82.4,
        ];
        const CLEAR: [f32; 15] = [
            12.0, -15.0, 18.2, -14.9, -15.0, 16.4, -14.9, 16.9, -15.0, -15.0, 16.5, -15.0, 16.2,
            -14.4, -15.0,
        ];
        let mut denoiser = Denoiser::new(WEIGHTS).unwrap();
        let samples: Vec<_> = voice().zip(hiss()).map(|(a, b)| a + b).collect();
        for (i, block) in samples.as_chunks().0.iter().enumerate() {
            // (The original takes everything as loud as it is.)
            denoiser.loudest = USUAL;
            let mut block = *block;
            let clear = denoiser.process(&mut block, true);
            if i % 20 == 19 {
                let (loud, i) = (loud(&block), i / 20);
                let right = (loud - LOUD[i]).abs() < if LOUD[i] > -40.0 { 0.5 } else { 3.0 };
                assert!(right, "{i}: {loud}, not {}", LOUD[i]);
                assert!(
                    (clear - CLEAR[i]).abs() < 0.7,
                    "{i}: {clear}, not {}",
                    CLEAR[i]
                );
            }
        }
    }

    #[test]
    fn the_voice_stays_and_the_noise_goes() {
        for level in [1.0, 0.03] {
            let voice: Vec<_> = voice().map(|sample| sample * level).collect();
            let noisy = voice
                .iter()
                .zip(hiss())
                .map(|(voice, hiss)| voice + hiss * level);
            let left = denoise(noisy);
            // (It's a block late.)
            let off = left[BLOCK..]
                .iter()
                .zip(&voice)
                .map(|(left, voice)| left - voice);
            let off = loud(&off.collect::<Vec<_>>()[RATE..]);
            let (voice, hiss) = (loud(&voice[RATE..]), -41.2 + 20.0 * level.log10());
            assert!(
                off < voice - 18.0 && off < hiss - 8.0,
                "{off} dB, of {voice} and {hiss}"
            );
        }
    }

    #[test]
    fn noise_is_less_work_while_nobody_talks() {
        let mut denoiser = Denoiser::new(WEIGHTS).unwrap();
        let mut left = |samples: Vec<f32>| {
            let blocks = samples.as_chunks::<BLOCK>().0.iter();
            let left = blocks.map(|block| {
                let mut block = *block;
                denoiser.process(&mut block, false);
                loud(&block)
            });
            left.collect::<Vec<_>>()
        };
        // Nothing at all is left of noise then (once it's clear that it's some).
        let of_hiss = left(hiss().collect());
        assert!(of_hiss[200..].iter().all(|loud| *loud <= -100.0));
        // But all of the voice, soon after it starts.
        let samples: Vec<_> = voice().zip(hiss()).map(|(a, b)| a + b).collect();
        let all: Vec<_> = samples
            .as_chunks::<BLOCK>()
            .0
            .iter()
            .map(|b| loud(b))
            .collect();
        for (i, left) in left(samples).into_iter().enumerate().skip(1) {
            if all[i - 1] > -30.0 {
                assert!(left > -40.0, "{i}: {left}, of {}", all[i - 1]);
            }
        }
    }

    #[test]
    fn it_works_without_new_instructions_too() {
        let mut both = [Speed::best(), Speed::Usual].map(|speed| {
            let mut denoiser = Denoiser::new(WEIGHTS).unwrap();
            denoiser.network.speed = speed;
            denoiser
        });
        let samples: Vec<_> = voice().zip(hiss()).map(|(a, b)| a + b).collect();
        for block in &samples.as_chunks::<BLOCK>().0[..60] {
            let [a, b] = both.each_mut().map(|denoiser| {
                let mut block = *block;
                denoiser.process(&mut block, true);
                block
            });
            let off = a.iter().zip(&b).map(|(a, b)| (a - b).abs());
            assert!(off.fold(0.0, f32::max) < 1e-4);
        }
    }

    #[test]
    fn it_gets_over_what_is_no_number() {
        let mut denoiser = Denoiser::new(WEIGHTS).unwrap();
        denoiser.process(&mut [f32::NAN; BLOCK], true);
        denoiser.process(&mut [f32::INFINITY; BLOCK], true);
        let mut left = Vec::new();
        for block in voice().collect::<Vec<_>>().as_chunks().0 {
            let mut block = *block;
            denoiser.process(&mut block, true);
            left.extend(block);
        }
        assert!((loud(&left) - loud(&voice().collect::<Vec<_>>())).abs() < 1.0);
    }

    #[test]
    fn nothing_stays_nothing() {
        let left = denoise(std::iter::repeat_n(0.0, RATE));
        assert_eq!(left, vec![0.0; RATE]);
    }

    #[test]
    fn what_is_no_network_is_none() {
        assert!(Denoiser::new(&WEIGHTS[1..]).is_none());
        assert!(Denoiser::new(&[WEIGHTS, &[0]].concat()).is_none());
        assert!(Denoiser::new(&[]).is_none());
    }
}
