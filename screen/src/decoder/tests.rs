use super::*;
use crate::{
    encoder::{Encoder, EncoderConfig, LEAST_SIZE, Source},
    testing::{self, Scene},
};
use std::time::{Duration, Instant};

/// Every GPU that encodes, with every one that decodes: a moving scene comes out as it went in,
/// and it goes on after pictures got lost.
#[test]
fn what_is_encoded_can_be_decoded() {
    for from in testing::gpus() {
        for to in testing::gpus() {
            for size in [(1280, 720), (1918, 1078), (2560, 1440), LEAST_SIZE] {
                round_trip(&from, &to, size);
            }
        }
    }
}

fn round_trip(from: &Gpu, to: &Gpu, size: (u32, u32)) {
    let what = format!("{} to {}, {size:?}", from.name, to.name);
    let mut scene = Scene::new(from, size);
    let source = Source {
        gpu: from.clone(),
        texture: scene.texture.clone(),
        size,
    };
    let cfg = EncoderConfig {
        bitrate: 30_000_000,
        fps: 60,
    };
    let mut encoder = match Encoder::new(&source, &cfg) {
        Ok(encoder) => encoder,
        Err(e) => return eprintln!("{what}: no encoder: {e:#}"),
    };
    let mut decoder = Decoder::new(to).unwrap();
    let mut worst = f64::MAX;
    let (mut encoding, mut decoding) = (Duration::ZERO, Duration::ZERO);
    let mut skipped = None;
    let mut depths = Vec::new();
    for id in 0..90 {
        scene.draw(id);
        let mut data = Vec::new();
        // Two get lost, and the encoder is told a bit later.
        if id == 45 {
            let repaired = encoder.invalidate(40, 41).unwrap();
            if !repaired {
                encoder.request_keyframe();
            }
            skipped = None;
        }
        let began = Instant::now();
        let depth = encoder.encode(&scene.texture, &mut data, id);
        let depth = depth.unwrap().unwrap();
        encoding += began.elapsed();
        encoder.release().unwrap();
        depths.push(depth);

        if id == 40 {
            skipped = Some(());
        }
        if skipped.is_some() {
            continue;
        }
        let began = Instant::now();
        let picture = decoder.decode(&data).unwrap_or_else(|e| {
            panic!("{what}: picture {id} (depth {depth}): {e:#}");
        });
        assert_eq!(picture.size, size, "{what}");
        assert!(!picture.color.bt709 && !picture.color.full_range);
        testing::finish(to);
        decoding += began.elapsed();
        // (The first has to make do with as many bytes as the others.)
        if id % 15 == 14 || id == 45 {
            let (texture, size) = (picture.texture.clone(), picture.size);
            let psnr = testing::psnr(&scene.luma(), &testing::luma(to, &texture, size));
            worst = worst.min(psnr);
        }
    }
    eprintln!(
        "{what}: {worst:.1} dB at worst, encoding {:?}, decoding {:?}, after the loss {}",
        encoding / 90,
        decoding / 85,
        depths[45]
    );
    assert!(worst > 32.0, "{what}: {worst} dB");
}

#[test]
fn nonsense_is_turned_down() {
    let Some(gpu) = testing::gpus().into_iter().next() else {
        return;
    };
    let mut decoder = Decoder::new(&gpu).unwrap();
    for nonsense in [&[][..], &[1, 2, 3], &[0, 0, 1, 2, 1, 0x80], &[0; 99]] {
        assert!(decoder.decode(nonsense).is_err());
    }
}
