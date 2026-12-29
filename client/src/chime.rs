//! The short, soft sounds of someone entering or leaving the voice channel the user is in, or
//! starting to share their screen there. And of a message that names the user.

use crate::voice;
use koeyo_common::voice::RATE;
use std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Chime {
    /// The user entered.
    Joined,
    /// The user left.
    Left,
    /// Someone else entered.
    Came,
    /// Someone else left.
    Went,
    /// Someone started to share their screen.
    Shares,
    /// A message names the user.
    Called,
}

/// Plays it on these speakers (or the system's). `level` is what it's multiplied with.
pub fn play(chime: Chime, level: f32, speakers: Option<String>) {
    voice::play_once(sound(chime), level, speakers);
}

/// Soft notes, like a small bell: two up for coming, two down for going, three up for sharing. And
/// two that are higher and further apart for being called, to know that from who comes.
fn sound(chime: Chime) -> Vec<f32> {
    // E4, A4 and C#5: low enough not to be shrill.
    let (low, high, higher) = (329.63, 440.0, 554.37);
    // B4 and E5.
    let (call, answer) = (493.88, 659.26);
    let (notes, loudness): (&[f32], f32) = match chime {
        Chime::Joined => (&[low, high], 0.16),
        Chime::Left => (&[high, low], 0.16),
        Chime::Came => (&[low, high], 0.11),
        Chime::Went => (&[high, low], 0.11),
        Chime::Shares => (&[low, high, higher], 0.12),
        Chime::Called => (&[call, answer], 0.13),
    };
    let gap = match chime {
        Chime::Called => 0.13,
        _ => 0.085,
    };
    let gap = (RATE as f32 * gap) as usize;
    let ring = (RATE as f32 * 0.42) as usize;
    let mut out = vec![0.0; gap * (notes.len() - 1) + ring];
    for (i, pitch) in notes.iter().enumerate() {
        for t in 0..ring {
            let s = t as f32 / RATE as f32;
            // Soft at the start, so it doesn't click, then fading away.
            let attack = (s / 0.006).min(1.0);
            let fade = (-s * 9.0).exp();
            let tone =
                (TAU * pitch * s).sin() + 0.25 * (TAU * pitch * 2.0 * s).sin() * (-s * 14.0).exp();
            out[i * gap + t] += tone * attack * fade * loudness;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chimes_are_soft_and_short() {
        for chime in [
            Chime::Joined,
            Chime::Left,
            Chime::Came,
            Chime::Went,
            Chime::Shares,
            Chime::Called,
        ] {
            let sound = sound(chime);
            let loudest = sound.iter().fold(0.0f32, |a, s| a.max(s.abs()));
            assert!(loudest < 0.3, "{chime:?} peaks at {loudest}");
            assert!(loudest > 0.05);
            assert!(sound.len() < RATE);
            // It ends in silence, without a click.
            assert!(sound.last().unwrap().abs() < 0.01);
        }
    }

    #[test]
    fn coming_goes_up_and_going_goes_down() {
        let first_half = |chime| {
            let sound = sound(chime);
            // Zero crossings in the first note, before the second starts.
            let part = &sound[..(RATE as f32 * 0.08) as usize];
            part.windows(2)
                .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                .count()
        };
        assert!(first_half(Chime::Joined) < first_half(Chime::Left));
    }
}
