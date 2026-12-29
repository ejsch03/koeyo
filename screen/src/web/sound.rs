//! The sound of what's shared, as the browser records it.

use super::capture::{Reading, Target};
use anyhow::Result;
use js_sys::Float32Array;
use koeyo_common::{sound::CHANNELS, voice::RATE};
use wasm_bindgen::JsCast;
use web_sys::{AudioData, AudioDataCopyToOptions, AudioSampleFormat};

/// Recording what can be heard of something that's shared. It ends when this is dropped.
pub struct Recording(#[expect(dead_code, reason = "it's dropped")] Reading);

impl Recording {
    /// Passes what can be heard to `hear`: samples from -1 to 1 at [`RATE`], left and right in
    /// turn.
    pub fn start(target: Target, mut hear: impl FnMut(&[f32]) + 'static) -> Result<Self> {
        let mut sides = [Vec::new(), Vec::new()];
        let mut both = Vec::new();
        let mut speed = Speed::default();
        let takes = move |sound: Option<wasm_bindgen::JsValue>| {
            let Some(sound) = sound.map(JsCast::unchecked_into::<AudioData>) else {
                return;
            };
            let read = read(&sound, &mut sides);
            let rate = sound.sample_rate();
            sound.close();
            if let Err(e) = read {
                return tracing::warn!("what's shared can't be heard: {}", super::said(&e));
            }
            both.clear();
            speed.change(rate, &sides, &mut both);
            if !both.is_empty() {
                hear(&both);
            }
        };
        Reading::sound(target, takes).map(Self)
    }
}

/// Reads the left side, and the right one, which is the same if there's only one.
fn read(sound: &AudioData, sides: &mut [Vec<f32>; CHANNELS]) -> Result<(), wasm_bindgen::JsValue> {
    let channels = sound.number_of_channels();
    for (side, i) in sides.iter_mut().zip(0..) {
        let how = AudioDataCopyToOptions::new(u32::min(i, channels.saturating_sub(1)));
        how.set_format(AudioSampleFormat::F32Planar);
        let samples = Float32Array::new_with_length(sound.number_of_frames());
        sound.copy_to_with_buffer_source(&samples, &how)?;
        side.clear();
        side.resize(samples.length() as usize, 0.0);
        samples.copy_to(side);
    }
    Ok(())
}

/// Browsers record as many samples a second as the system plays, which are mostly as many as are
/// needed. If not, there are some made up in between.
#[derive(Default)]
struct Speed {
    /// How far between the last sample and the next one it goes on.
    at: f64,
    last: [f32; CHANNELS],
}

impl Speed {
    fn change(&mut self, rate: f32, sides: &[Vec<f32>; CHANNELS], both: &mut Vec<f32>) {
        let [left, right] = sides;
        if rate as usize == RATE {
            return both.extend(left.iter().zip(right).flat_map(|(l, r)| [*l, *r]));
        }
        let step = f64::from(rate) / RATE as f64;
        for (l, r) in left.iter().zip(right) {
            let next = [*l, *r];
            while self.at < 1.0 {
                for (last, next) in self.last.iter().zip(next) {
                    both.push(last + (next - last) * self.at as f32);
                }
                self.at += step;
            }
            self.at -= 1.0;
            self.last = next;
        }
    }
}
