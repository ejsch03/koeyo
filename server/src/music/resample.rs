//! From the 44.1 kHz that songs have to the 48 kHz of everything else.

use super::tape::{RATE as FROM, Sample};
use koeyo_common::voice::RATE as TO;
use std::f64::consts::PI;

/// For each 147 samples, there are 160.
const UP: usize = 160;
const DOWN: usize = 147;
const _: () = assert!(FROM * UP == TO * DOWN);

/// Samples that each one is made of.
const TAPS: usize = 48;

/// How much the filter suppresses what isn't to be heard (Kaiser's β): some 70 dB.
const BETA: f64 = 7.0;

/// What comes out for the samples of one 10 ms frame.
pub const IN: usize = FROM / 100;
pub const OUT: usize = TO / 100;

pub struct Resampler {
    /// For each of the [`UP`] places between two samples, what each of the samples around it
    /// counts.
    filter: Vec<[f32; TAPS]>,
    /// What came in that's still needed: what was there before first.
    held: Vec<Sample>,
    /// How many samples came out so far, in a cycle of [`UP`].
    made: usize,
}

impl Resampler {
    pub fn new() -> Self {
        let filter = (0..UP)
            .map(|phase| {
                let at = phase as f64 / UP as f64;
                std::array::from_fn(|i| {
                    // How far that sample is from where the new one is.
                    let away = at + (TAPS / 2 - 1) as f64 - i as f64;
                    (sinc(away) * kaiser(away / (TAPS / 2) as f64)) as f32
                })
            })
            .collect();
        Self {
            filter,
            held: vec![[0.0; 2]; TAPS],
            made: 0,
        }
    }

    /// Takes the samples of a frame; returns those it makes of them.
    pub fn frame(&mut self, input: &[Sample; IN]) -> [Sample; OUT] {
        self.held.extend_from_slice(input);
        let mut out = [[0.0; 2]; OUT];
        for out in &mut out {
            let at = self.made * DOWN;
            let (first, phase) = (at / UP + 1, at % UP);
            let around = &self.held[first..first + TAPS];
            for (sample, weight) in around.iter().zip(&self.filter[phase]) {
                out[0] += sample[0] * weight;
                out[1] += sample[1] * weight;
            }
            self.made += 1;
        }
        // A frame is whole cycles, so the next starts as this one did.
        debug_assert_eq!(self.made % UP, 0);
        self.made = 0;
        let used = self.held.len() - TAPS;
        self.held.drain(..used);
        out
    }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

fn kaiser(x: f64) -> f64 {
    if x.abs() > 1.0 {
        return 0.0;
    }
    bessel(BETA * (1.0 - x * x).sqrt()) / bessel(BETA)
}

/// I₀.
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..30 {
        term *= (x / 2.0 / k as f64).powi(2);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, frames: usize) -> Vec<[Sample; OUT]> {
        let mut resampler = Resampler::new();
        let mut i = 0;
        (0..frames)
            .map(|_| {
                let input = std::array::from_fn(|_| {
                    let value = (2.0 * PI * hz * i as f64 / FROM as f64).sin() as f32;
                    i += 1;
                    [value, -value]
                });
                resampler.frame(&input)
            })
            .collect()
    }

    /// How loud `hz` is in what came out, and how loud the rest.
    fn loudness(out: &[Sample], hz: f64) -> (f64, f64) {
        let (mut re, mut im, mut all) = (0.0, 0.0, 0.0);
        for (i, s) in out.iter().enumerate() {
            let turn = 2.0 * PI * hz * i as f64 / TO as f64;
            re += f64::from(s[0]) * turn.cos();
            im += f64::from(s[0]) * turn.sin();
            all += f64::from(s[0]).powi(2);
        }
        let n = out.len() as f64;
        // The power of each: half of the square of a tone's amplitude.
        let tone = 2.0 * (re * re + im * im) / (n * n);
        (tone, all / n - tone)
    }

    #[test]
    fn tones_stay_as_they_are() {
        for hz in [100.0, 1000.0, 15000.0] {
            let out: Vec<Sample> = tone(hz, 100).into_iter().skip(1).flatten().collect();
            let (tone, rest) = loudness(&out, hz);
            assert!((tone - 0.5).abs() < 0.01, "{hz} Hz: {tone}");
            assert!(10.0 * (rest / tone).log10() < -60.0, "{hz} Hz: {rest}");
            assert!(out.iter().all(|s| s[0] == -s[1]));
        }
    }
}
