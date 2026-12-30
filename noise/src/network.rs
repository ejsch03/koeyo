//! The network: DeepFilterNet3, in its variant that doesn't wait for what comes next.
//!
//! It gets how loud each of 32 bands is and what the lower frequencies look like, and says how much
//! of each band is speech. For the lower frequencies, where most of a voice is, it also says how to
//! put together the last moments of each, so that the voice in them stays and noise cancels out.

use crate::{
    math::{Recurrent, Speed, WIDTH, sigmoid, tanh},
    weights::Reader,
};

/// The bands, and the lower frequencies.
pub const BANDS: usize = 32;
pub const LOWER: usize = 96;

/// How many moments a lower frequency is put together of.
pub const MOMENTS: usize = 5;

/// How many numbers there are for each band or frequency inside of the network.
const CHANNELS: usize = 64;

type Channels = [f32; CHANNELS];

/// What the network says of a moment.
pub struct Said {
    /// How much of each band is speech.
    pub bands: [f32; BANDS],
    /// What to multiply the last moments of each lower frequency with, the oldest first: complex
    /// numbers.
    pub lower: [[[f32; 2]; MOMENTS]; LOWER],
    /// How much louder speech is than noise, in dB: from -15 to 35.
    pub clearness: f32,
}

/// What it needs of the last moments: the newest is at the end.
struct Past<T, const N: usize>([Box<T>; N]);

impl<T, const N: usize> Past<T, N> {
    fn new(empty: impl Fn() -> T) -> Self {
        Self(std::array::from_fn(|_| Box::new(empty())))
    }

    /// Goes on by a moment, which is what's returned: it's to be written over.
    fn next(&mut self) -> &mut T {
        self.0.rotate_left(1);
        &mut self.0[N - 1]
    }
}

/// Looks at each frequency, the ones beside it and the moments before, each channel for itself.
/// By time and frequency.
struct Across(Vec<[Channels; 3]>);

impl Across {
    fn read(reader: &mut Reader, times: usize) -> Option<Self> {
        Some(Self(reader.rows(times * 3)?.as_chunks().0.to_vec()))
    }

    /// `STEP` is 2 if there's only something for every other frequency.
    #[inline(always)]
    fn apply<const STEP: usize, const IN: usize>(
        &self,
        past: &[Box<[Channels; IN]>],
        out: &mut [Channels],
    ) {
        for (at, out) in out.iter_mut().enumerate() {
            *out = [0.0; CHANNELS];
            for (weights, input) in self.0.iter().zip(past) {
                for (beside, weights) in weights.iter().enumerate() {
                    if let Some(input) = input.get((at * STEP + beside).wrapping_sub(1)) {
                        for ((out, weight), input) in out.iter_mut().zip(weights).zip(input) {
                            *out += weight * input;
                        }
                    }
                }
            }
        }
    }
}

/// Mixes the channels of each frequency, and keeps what's above 0.
struct Mix {
    weights: Vec<Channels>,
    bias: Vec<Channels>,
}

impl Mix {
    fn read(reader: &mut Reader) -> Option<Self> {
        Some(Self {
            weights: reader.rows(CHANNELS)?,
            bias: reader.rows(1)?,
        })
    }

    #[inline(always)]
    fn apply(&self, frequencies: &mut [Channels]) {
        /// How many are worked on at once: they fit into a processor's registers.
        const SOME: usize = 16;
        for channels in frequencies {
            let input = *channels;
            for (some, out) in channels.as_chunks_mut::<SOME>().0.iter_mut().enumerate() {
                let mut sums = self.bias[0].as_chunks::<SOME>().0[some];
                for (input, weights) in input.iter().zip(&self.weights) {
                    let weights = &weights.as_chunks::<SOME>().0[some];
                    for (sum, weight) in sums.iter_mut().zip(weights) {
                        *sum += input * weight;
                    }
                }
                *out = sums.map(|sum| sum.max(0.0));
            }
        }
    }
}

/// Both, one after the other.
struct Look {
    across: Across,
    mix: Mix,
}

impl Look {
    fn read(reader: &mut Reader, times: usize) -> Option<Self> {
        Some(Self {
            across: Across::read(reader, times)?,
            mix: Mix::read(reader)?,
        })
    }

    #[inline(always)]
    fn apply<const STEP: usize, const IN: usize>(
        &self,
        past: &[Box<[Channels; IN]>],
        out: &mut [Channels],
    ) {
        self.across.apply::<STEP, IN>(past, out);
        self.mix.apply(out);
    }
}

/// Mixes numbers, each group of them for itself.
struct Groups<const IN: usize, const OUT: usize>(Vec<[f32; OUT]>);

impl<const IN: usize, const OUT: usize> Groups<IN, OUT> {
    fn read(reader: &mut Reader, groups: usize) -> Option<Self> {
        Some(Self(reader.rows(groups * IN)?))
    }

    #[inline(always)]
    fn apply(&self, input: &[f32], out: &mut [f32]) {
        let groups = self.0.as_chunks::<IN>().0.iter();
        let (input, out) = (input.as_chunks::<IN>().0, out.as_chunks_mut::<OUT>().0);
        for ((weights, input), out) in groups.zip(input).zip(out) {
            let mut sums = [0.0; OUT];
            for (weights, input) in weights.iter().zip(input) {
                for (sum, weight) in sums.iter_mut().zip(weights) {
                    *sum += input * weight;
                }
            }
            *out = sums;
        }
    }
}

/// What was seen when it was looked at more closely, which goes into what's made of it.
struct Beside {
    weights: Vec<Channels>,
    bias: Vec<Channels>,
}

impl Beside {
    fn read(reader: &mut Reader) -> Option<Self> {
        Some(Self {
            weights: reader.rows(1)?,
            bias: reader.rows(1)?,
        })
    }

    #[inline(always)]
    fn add(&self, seen: &[Channels], to: &mut [Channels]) {
        for (seen, to) in seen.iter().zip(to) {
            for i in 0..CHANNELS {
                to[i] += (seen[i] * self.weights[0][i] + self.bias[0][i]).max(0.0);
            }
        }
    }
}

/// Makes twice as many frequencies.
struct Finer {
    weights: Vec<Channels>,
    mix: Mix,
}

impl Finer {
    fn read(reader: &mut Reader) -> Option<Self> {
        Some(Self {
            weights: reader.rows(3)?,
            mix: Mix::read(reader)?,
        })
    }

    #[inline(always)]
    fn apply<const IN: usize, const OUT: usize>(
        &self,
        input: &[Channels; IN],
        out: &mut [Channels; OUT],
    ) {
        *out = [[0.0; CHANNELS]; OUT];
        for (at, input) in input.iter().enumerate() {
            for (beside, weights) in self.weights.iter().enumerate() {
                if let Some(out) = out.get_mut((at * 2 + beside).wrapping_sub(1)) {
                    for i in 0..CHANNELS {
                        out[i] += input[i] * weights[i];
                    }
                }
            }
        }
        self.mix.apply(out);
    }
}

/// What it learned.
struct Learned {
    // To see what's there.
    bands: Across,
    bands_bias: Vec<Channels>,
    bands_closer: [Look; 3],
    lower: Look,
    lower_closer: Look,
    lower_all: Groups<192, 32>,
    seen_in: Groups<32, 32>,
    seen_out: Groups<32, 32>,
    clearness: Vec<[f32; WIDTH]>,
    clearness_bias: f32,
    // To say how much of the bands is speech.
    bands_in: Groups<32, 32>,
    bands_out: Groups<32, 32>,
    third: (Beside, Look),
    second: (Beside, Finer),
    first: (Beside, Finer),
    whole: Beside,
    bands_last: Vec<[Channels; 3]>,
    bands_last_bias: f32,
    // To say how to put together the lower frequencies.
    lower_in: Groups<64, 64>,
    lower_past: Groups<32, 32>,
    lower_out: Groups<32, 60>,
    /// By time, and by what comes out of each half of the channels.
    lower_direct: Vec<[[f32; CHANNELS / 2]; 2 * MOMENTS]>,
    lower_mix: Vec<[f32; 2 * MOMENTS]>,
    lower_mix_bias: Vec<[f32; 2 * MOMENTS]>,
    /// One sees what's there, two say how much of the bands is speech, and three are for the lower
    /// frequencies.
    recurrent: Vec<Recurrent>,
}

impl Learned {
    fn read(bytes: &[u8]) -> Option<Self> {
        let from = &mut Reader(bytes);
        let bands = Across::read(from, 3)?;
        let bands_bias = from.rows(1)?;
        let bands_closer = [
            Look::read(from, 2)?,
            Look::read(from, 2)?,
            Look::read(from, 2)?,
        ];
        let lower = Look::read(from, 3)?;
        let lower_closer = Look::read(from, 2)?;
        let lower_all = Groups::read(from, 16)?;
        let seen_in = Groups::read(from, 16)?;
        let seen_out = Groups::read(from, 16)?;
        let clearness = from.rows(1)?;
        let clearness_bias = from.numbers(1)?[0];

        let bands_in = Groups::read(from, 16)?;
        let bands_out = Groups::read(from, 16)?;
        let third = (Beside::read(from)?, Look::read(from, 2)?);
        let second = (Beside::read(from)?, Finer::read(from)?);
        let first = (Beside::read(from)?, Finer::read(from)?);
        let whole = Beside::read(from)?;
        let bands_last = from.rows(2 * 3)?.as_chunks().0.to_vec();
        let bands_last_bias = from.numbers(1)?[0];

        let lower_in = Groups::read(from, 8)?;
        let lower_past = Groups::read(from, 16)?;
        let lower_out = Groups::read(from, 16)?;
        let lower_direct = from.rows(MOMENTS * 2 * MOMENTS)?.as_chunks().0.to_vec();
        let lower_mix = from.rows(2 * MOMENTS)?;
        let lower_mix_bias = from.rows(1)?;

        let biases: Vec<_> = (0..6).map(|_| from.rows(6)).collect::<Option<_>>()?;
        let recurrent = biases.into_iter().map(|bias| {
            Some(Recurrent {
                of_input: from.matrix(3 * WIDTH, WIDTH)?,
                of_state: from.matrix(3 * WIDTH, WIDTH)?,
                bias,
            })
        });
        let recurrent = recurrent.collect::<Option<_>>()?;
        let all = Self {
            bands,
            bands_bias,
            bands_closer,
            lower,
            lower_closer,
            lower_all,
            seen_in,
            seen_out,
            clearness,
            clearness_bias,
            bands_in,
            bands_out,
            third,
            second,
            first,
            whole,
            bands_last,
            bands_last_bias,
            lower_in,
            lower_past,
            lower_out,
            lower_direct,
            lower_mix,
            lower_mix_bias,
            recurrent,
        };
        from.0.is_empty().then_some(all)
    }
}

pub struct Network {
    learned: Learned,
    pub speed: Speed,
    bands: Past<[Channels; BANDS], 3>,
    whole: Past<[Channels; BANDS], 2>,
    first: Past<[Channels; BANDS / 2], 2>,
    second: Past<[Channels; BANDS / 4], 2>,
    lower: Past<[Channels; LOWER], 3>,
    lower_seen: Past<[Channels; LOWER], MOMENTS>,
    third: Past<[Channels; BANDS / 4], 2>,
    last: Past<[Channels; BANDS], 2>,
    /// What the recurrent layers said last.
    states: [Box<[f32; WIDTH]>; 6],
}

impl Network {
    /// `None` if it's not what `weights.py` wrote.
    pub fn new(weights: &[u8]) -> Option<Self> {
        Some(Self {
            learned: Learned::read(weights)?,
            speed: Speed::best(),
            bands: Past::new(|| [[0.0; CHANNELS]; BANDS]),
            whole: Past::new(|| [[0.0; CHANNELS]; BANDS]),
            first: Past::new(|| [[0.0; CHANNELS]; BANDS / 2]),
            second: Past::new(|| [[0.0; CHANNELS]; BANDS / 4]),
            lower: Past::new(|| [[0.0; CHANNELS]; LOWER]),
            lower_seen: Past::new(|| [[0.0; CHANNELS]; LOWER]),
            third: Past::new(|| [[0.0; CHANNELS]; BANDS / 4]),
            last: Past::new(|| [[0.0; CHANNELS]; BANDS]),
            states: std::array::from_fn(|_| Box::new([0.0; WIDTH])),
        })
    }

    /// Goes on by a moment, with how loud the bands are and what the lower frequencies look like.
    /// If speech is less clear than `least`, it says nothing but that, which is a sixth of the
    /// work, and returns `false`.
    pub fn step(
        &mut self,
        bands: &[f32; BANDS],
        lower: &[[f32; 2]; LOWER],
        least: f32,
        said: &mut Said,
    ) -> bool {
        #[cfg(target_arch = "x86_64")]
        if self.speed == Speed::Wide {
            #[target_feature(enable = "avx2")]
            fn step(
                it: &mut Network,
                bands: &[f32; BANDS],
                lower: &[[f32; 2]; LOWER],
                least: f32,
                said: &mut Said,
            ) -> bool {
                it.step_inline(bands, lower, least, said)
            }
            // SAFETY: the processor has AVX2 (see `Speed::best`).
            return unsafe { step(self, bands, lower, least, said) };
        }
        self.step_inline(bands, lower, least, said)
    }

    #[inline(always)]
    fn step_inline(
        &mut self,
        bands: &[f32; BANDS],
        lower: &[[f32; 2]; LOWER],
        least: f32,
        said: &mut Said,
    ) -> bool {
        let learned = &self.learned;
        let [seeing, of_bands @ .., a, b, c] = &learned.recurrent[..] else {
            unreachable!("there are six");
        };
        let of_lower = [a, b, c];
        let (seen, states) = self.states.split_at_mut(1);
        let (states_of_bands, states_of_lower) = states.split_at_mut(2);

        // What's there. (All channels look at the same at first, or at one of the two numbers that
        // each of the lower frequencies has.)
        for (channels, band) in self.bands.next().iter_mut().zip(bands) {
            *channels = [*band; CHANNELS];
        }
        let whole = self.whole.next();
        learned.bands.apply::<1, _>(&self.bands.0, whole);
        for channels in whole {
            for (channel, bias) in channels.iter_mut().zip(&learned.bands_bias[0]) {
                *channel = (*channel + bias).max(0.0);
            }
        }
        let [first, second, third] = &learned.bands_closer;
        first.apply::<2, _>(&self.whole.0, self.first.next());
        second.apply::<2, _>(&self.first.0, self.second.next());
        let mut closest = [[0.0; CHANNELS]; BANDS / 4];
        third.apply::<1, _>(&self.second.0, &mut closest);
        for (channels, number) in self.lower.next().iter_mut().zip(lower) {
            channels[..CHANNELS / 2].fill(number[0]);
            channels[CHANNELS / 2..].fill(number[1]);
        }
        let (look, seen_lower) = (&learned.lower, self.lower_seen.next());
        look.apply::<1, _>(&self.lower.0, seen_lower);
        let mut lower_closer = [[0.0; CHANNELS]; LOWER / 2];
        let last_two = &self.lower_seen.0[MOMENTS - 2..];
        learned
            .lower_closer
            .apply::<2, _>(last_two, &mut lower_closer);

        let mut all = [0.0; WIDTH];
        learned
            .lower_all
            .apply(lower_closer.as_flattened(), &mut all);
        for (all, closest) in all.iter_mut().zip(closest.as_flattened()) {
            *all = all.max(0.0) + closest;
        }
        let mut input = [0.0; WIDTH];
        learned.seen_in.apply(&all, &mut input);
        keep_above_0(&mut input);
        seeing.step(self.speed, &input, &mut seen[0]);
        learned.seen_out.apply(&*seen[0], &mut all);
        keep_above_0(&mut all);
        let clearness = sum_of_products(&all, &learned.clearness[0]) + learned.clearness_bias;
        said.clearness = sigmoid(clearness) * 50.0 - 15.0;
        if said.clearness < least {
            return false;
        }

        // How much of the bands is speech.
        learned.bands_in.apply(&all, &mut input);
        keep_above_0(&mut input);
        for (layer, state) in of_bands.iter().zip(states_of_bands) {
            layer.step(self.speed, &input, state);
            input = **state;
        }
        let third = self.third.next();
        learned.bands_out.apply(&input, third.as_flattened_mut());
        keep_above_0(third.as_flattened_mut());
        learned.third.0.add(&closest, third);
        let mut coarse = [[0.0; CHANNELS]; BANDS / 4];
        learned.third.1.apply::<1, _>(&self.third.0, &mut coarse);
        learned.second.0.add(&*self.second.0[1], &mut coarse);
        let mut finer = [[0.0; CHANNELS]; BANDS / 2];
        learned.second.1.apply(&coarse, &mut finer);
        learned.first.0.add(&*self.first.0[1], &mut finer);
        let last = self.last.next();
        learned.first.1.apply(&finer, last);
        learned.whole.add(&*self.whole.0[1], last);
        for (at, band) in said.bands.iter_mut().enumerate() {
            let mut sum = learned.bands_last_bias;
            for (weights, input) in learned.bands_last.iter().zip(&self.last.0) {
                for (beside, weights) in weights.iter().enumerate() {
                    if let Some(input) = input.get((at + beside).wrapping_sub(1)) {
                        sum += sum_of_products(input, weights);
                    }
                }
            }
            *band = sigmoid(sum);
        }

        // How to put together the lower frequencies.
        learned.lower_in.apply(&all, &mut input);
        keep_above_0(&mut input);
        for (layer, state) in of_lower.into_iter().zip(states_of_lower) {
            layer.step(self.speed, &input, state);
            input = **state;
        }
        let mut past = [0.0; WIDTH];
        learned.lower_past.apply(&all, &mut past);
        for (input, past) in input.iter_mut().zip(past) {
            *input += past;
        }
        let out = said.lower.as_flattened_mut().as_flattened_mut();
        learned.lower_out.apply(&input, out);
        for (at, out) in out
            .as_chunks_mut::<{ 2 * MOMENTS }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let mut direct = [0.0; 2 * MOMENTS];
            for (weights, seen) in learned.lower_direct.iter().zip(&self.lower_seen.0) {
                let halves = seen[at].as_chunks::<{ CHANNELS / 2 }>().0;
                for (i, (direct, weights)) in direct.iter_mut().zip(weights).enumerate() {
                    *direct += sum_of_products(&halves[i / MOMENTS], weights);
                }
            }
            let mut mixed = learned.lower_mix_bias[0];
            for (direct, weights) in direct.iter().zip(&learned.lower_mix) {
                for (mixed, weight) in mixed.iter_mut().zip(weights) {
                    *mixed += direct * weight;
                }
            }
            for (out, mixed) in out.iter_mut().zip(mixed) {
                *out = tanh(*out) + mixed.max(0.0);
            }
        }
        true
    }
}

#[inline(always)]
fn keep_above_0(numbers: &mut [f32]) {
    for number in numbers {
        *number = number.max(0.0);
    }
}

#[inline(always)]
fn sum_of_products(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0; 8];
    for (a, b) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        for i in 0..8 {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum()
}
