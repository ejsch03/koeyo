//! What the network takes most of its time for. All of it is written so that the compiler makes use
//! of what a processor can do at once.

use crate::weights::Matrix;

/// What the processor can do. The results are the same with either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    /// What every processor can that koeyo is built for.
    Usual,
    /// AVX2, which those from after 2013 have, but for some of the cheapest.
    #[cfg(target_arch = "x86_64")]
    Wide,
}

impl Speed {
    pub fn best() -> Self {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            return Self::Wide;
        }
        Self::Usual
    }
}

/// Adds up the products of a row with what comes in.
trait Dot: Copy {
    fn dot(self, row: &[i8], input: &[i16]) -> i32;
}

/// (In a browser, there are instructions for it that the compiler doesn't find by itself.)
#[derive(Clone, Copy)]
struct Usual;

impl Dot for Usual {
    #[inline(always)]
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    fn dot(self, row: &[i8], input: &[i16]) -> i32 {
        let (row, input) = (row.as_chunks::<16>().0, input.as_chunks::<16>().0);
        let mut sums = [0; 16];
        for (row, input) in row.iter().zip(input) {
            for ((sum, weight), input) in sums.iter_mut().zip(row).zip(input) {
                *sum += i32::from(*weight) * i32::from(*input);
            }
        }
        sums.iter().sum()
    }

    #[inline(always)]
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn dot(self, row: &[i8], input: &[i16]) -> i32 {
        use std::arch::wasm32::*;
        let mut sums = i32x4_splat(0);
        for (row, input) in row.as_chunks::<8>().0.iter().zip(input.as_chunks().0) {
            let &[a, b, c, d, e, f, g, h] = input;
            let input = i16x8(a, b, c, d, e, f, g, h);
            let row = i64x2_splat(i64::from_le_bytes(row.map(|weight| weight as u8)));
            let products = i32x4_dot_i16x8(i16x8_extend_low_i8x16(row), input);
            sums = i32x4_add(sums, products);
        }
        i32x4_extract_lane::<0>(sums)
            + i32x4_extract_lane::<1>(sums)
            + i32x4_extract_lane::<2>(sums)
            + i32x4_extract_lane::<3>(sums)
    }
}

/// Only made where the processor has AVX2.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct Wide;

#[cfg(target_arch = "x86_64")]
impl Dot for Wide {
    #[inline(always)]
    fn dot(self, row: &[i8], input: &[i16]) -> i32 {
        #[target_feature(enable = "avx2")]
        #[inline]
        fn dot(row: &[i8], input: &[i16]) -> i32 {
            use std::arch::x86_64::*;
            let mut sums = _mm256_setzero_si256();
            for (row, input) in row
                .as_chunks::<16>()
                .0
                .iter()
                .zip(input.as_chunks::<16>().0)
            {
                // SAFETY: both have as many bytes as are read.
                let (row, input) = unsafe {
                    let row = _mm_loadu_si128(row.as_ptr().cast());
                    (row, _mm256_loadu_si256(input.as_ptr().cast()))
                };
                let products = _mm256_madd_epi16(_mm256_cvtepi8_epi16(row), input);
                sums = _mm256_add_epi32(sums, products);
            }
            let sums = _mm_add_epi32(
                _mm256_castsi256_si128(sums),
                _mm256_extracti128_si256::<1>(sums),
            );
            let sums = _mm_add_epi32(sums, _mm_shuffle_epi32::<0b0100_1110>(sums));
            let sums = _mm_add_epi32(sums, _mm_shuffle_epi32::<0b1011_0001>(sums));
            _mm_cvtsi128_si32(sums)
        }
        // SAFETY: the processor has AVX2, or there would be no `Wide`.
        unsafe { dot(row, input) }
    }
}

/// How many numbers go from one recurrent layer to the next, and stay in each.
pub const WIDTH: usize = 512;

/// A recurrent layer (GRU): what it says next depends on all that came before.
pub struct Recurrent {
    pub of_input: Matrix,
    pub of_state: Matrix,
    /// Those of the input, and those of the state.
    pub bias: Vec<[f32; WIDTH]>,
}

impl Recurrent {
    /// Goes on by a moment: `state` is what it says then.
    pub fn step(&self, speed: Speed, input: &[f32; WIDTH], state: &mut [f32; WIDTH]) {
        #[cfg(target_arch = "x86_64")]
        if speed == Speed::Wide {
            #[target_feature(enable = "avx2")]
            fn step(it: &Recurrent, input: &[f32; WIDTH], state: &mut [f32; WIDTH]) {
                it.step_with(Wide, input, state);
            }
            // SAFETY: the processor has AVX2 (see `Speed::best`).
            return unsafe { step(self, input, state) };
        }
        let _ = speed;
        self.step_with(Usual, input, state);
    }

    #[inline(always)]
    fn step_with(&self, dot: impl Dot, input: &[f32; WIDTH], state: &mut [f32; WIDTH]) {
        // How much stays, how much of what was counts, and what's new.
        let [mut stays, mut counts, mut new] = self.of_input.times(dot, input);
        let [stays_of, counts_of, new_of] = self.of_state.times(dot, state);
        for i in 0..WIDTH {
            stays[i] = sigmoid(stays[i] + stays_of[i] + self.bias[0][i] + self.bias[3][i]);
            counts[i] = sigmoid(counts[i] + counts_of[i] + self.bias[1][i] + self.bias[4][i]);
        }
        for i in 0..WIDTH {
            new[i] = tanh(new[i] + self.bias[2][i] + counts[i] * (new_of[i] + self.bias[5][i]));
            state[i] = new[i] + stays[i] * (state[i] - new[i]);
        }
    }
}

impl Matrix {
    #[inline(always)]
    fn times(&self, dot: impl Dot, input: &[f32; WIDTH]) -> [[f32; WIDTH]; 3] {
        // With 16 bits, so that it all fits into 32 in the end: 512 * 127 * 32767 just does.
        let largest = input.iter().fold(1e-9, |a: f32, b| a.max(b.abs()));
        let finer = f32::from(i16::MAX) / largest;
        let whole = input.map(|number| round(number * finer) as i16);
        let mut out = [[0.0; WIDTH]; 3];
        let rows = self.weights.as_chunks::<WIDTH>().0.iter().zip(&self.scales);
        for (out, (row, scale)) in out.as_flattened_mut().iter_mut().zip(rows) {
            *out = dot.dot(row, &whole) as f32 * (scale / finer);
        }
        out
    }
}

/// The whole number closest to one that's not too large. (Added to this, there's no room for
/// more. Unlike `round`, every processor does that to many at once.)
#[inline(always)]
fn round(number: f32) -> i32 {
    const NO_ROOM: f32 = 1.5 * (1 << 23) as f32;
    ((number + NO_ROOM).to_bits() as i32).wrapping_sub(NO_ROOM.to_bits() as i32)
}

#[inline(always)]
fn exp(x: f32) -> f32 {
    let x = x.clamp(-60.0, 60.0);
    let twos = round(x * std::f32::consts::LOG2_E);
    let left = x - twos as f32 * std::f32::consts::LN_2;
    let series = 1.0 / 24.0 + left * (1.0 / 120.0 + left * (1.0 / 720.0));
    let of_left = 1.0 + left * (1.0 + left * (0.5 + left * (1.0 / 6.0 + left * series)));
    of_left * f32::from_bits(((twos + 127) << 23) as u32)
}

#[inline(always)]
pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + exp(-x))
}

#[inline(always)]
pub fn tanh(x: f32) -> f32 {
    2.0 * sigmoid(2.0 * x) - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_are_right() {
        for i in -4000..4000 {
            let x = i as f32 * 0.01;
            assert!((tanh(x) - x.tanh()).abs() < 1e-6, "{x}");
            assert!((sigmoid(x) - 1.0 / (1.0 + (-x).exp())).abs() < 1e-6, "{x}");
        }
    }

    #[test]
    fn numbers_are_rounded() {
        for (number, whole) in [(0.4, 0), (-0.6, -1), (32767.0, 32767), (-32767.0, -32767)] {
            assert_eq!(round(number), whole);
        }
    }

    #[test]
    fn products_are_added_up_the_same_by_all() {
        let mut random = 1_u32;
        let mut next = || {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            random >> 8
        };
        let row: Vec<i8> = (0..WIDTH).map(|_| (next() % 255) as i8).collect();
        let input: Vec<i16> = (0..WIDTH).map(|_| (next() % 65535) as i16).collect();
        // (There's no -128, and no -32768.)
        let row: Vec<_> = row.iter().map(|w| (*w).max(-127)).collect();
        let input: Vec<_> = input.iter().map(|i| (*i).max(-32767)).collect();
        let most = (vec![-127; WIDTH], vec![-32767; WIDTH]);
        for (row, input) in [(row, input), most] {
            let pairs = row.iter().zip(&input);
            let sum: i64 = pairs.map(|(a, b)| i64::from(*a) * i64::from(*b)).sum();
            assert_eq!(i64::from(Usual.dot(&row, &input)), sum);
            #[cfg(target_arch = "x86_64")]
            if Speed::best() == Speed::Wide {
                assert_eq!(i64::from(Wide.dot(&row, &input)), sum);
            }
        }
    }
}
