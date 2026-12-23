//! The short, soft sounds of someone entering or leaving the voice channel the user is in, or
//! starting to share their screen there. And of a message that names the user.

use crate::voice;
use cpal::{
    BufferSize, StreamConfig,
    traits::{DeviceTrait, StreamTrait},
};
use std::{
    f32::consts::TAU,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};
use tracing::debug;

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

const RATE: u32 = 48_000;

/// Plays it on these speakers (or the system's), on a thread of its own. `level` is what it's
/// multiplied with.
pub fn play(chime: Chime, level: f32, speakers: Option<String>) {
    let spawned = thread::Builder::new().name("chime".into()).spawn(move || {
        if let Err(e) = play_now(chime, level, speakers.as_deref()) {
            debug!("no chime: {e:#}");
        }
    });
    if let Err(e) = spawned {
        debug!("no chime: {e}");
    }
}

fn play_now(chime: Chime, level: f32, speakers: Option<&str>) -> anyhow::Result<()> {
    let device = voice::speakers(speakers)?;
    let channels = device.default_output_config()?.channels();
    let sound = Arc::new(sound(chime));
    let config = StreamConfig {
        channels,
        sample_rate: RATE,
        buffer_size: BufferSize::Default,
    };
    let at = Arc::new(AtomicUsize::new(0));
    let (playing, played) = (sound.clone(), at.clone());
    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], _: &_| {
            let start = played.load(Relaxed);
            let frames = out.chunks_exact_mut(channels.into());
            let count = frames.len();
            for (i, frame) in frames.enumerate() {
                let sample = playing.get(start + i).copied().unwrap_or(0.0);
                frame.fill(sample * level);
            }
            played.store(start + count, Relaxed);
        },
        |e| debug!("chime: {e}"),
        None,
    )?;
    stream.play()?;
    // A little longer, for what the system holds back.
    let length = Duration::from_secs_f32(sound.len() as f32 / RATE as f32);
    thread::sleep(length + Duration::from_millis(150));
    Ok(())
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
            assert!(sound.len() < RATE as usize);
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
