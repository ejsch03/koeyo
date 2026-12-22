use super::*;
use crate::{
    decoder::Decoder,
    testing::{self, Scene},
};
use std::{sync::RwLock, time::Instant};

const SIZE: (u32, u32) = (1920, 1080);

/// Held while encoders are opened and encode, as tests run side by side: what's timed waits for
/// it, to have the GPU for itself.
static BUSY: RwLock<()> = RwLock::new(());

fn encoders(bitrate: u32) -> Vec<(Scene, Encoder, Gpu)> {
    let gpus = testing::gpus().into_iter();
    let encoder = |gpu: Gpu| {
        let scene = Scene::new(&gpu, SIZE);
        let source = Source {
            gpu: gpu.clone(),
            texture: scene.texture.clone(),
            size: SIZE,
        };
        let busy = BUSY.read().unwrap();
        let encoder = Encoder::new(&source, &EncoderConfig { bitrate, fps: 60 });
        drop(busy);
        match encoder {
            Ok(encoder) => Some((scene, encoder, gpu)),
            Err(e) => {
                eprintln!("{}: {e:#}", gpu.name);
                None
            }
        }
    };
    gpus.filter_map(encoder).collect()
}

fn encode(encoder: &mut Encoder, scene: &Scene, id: u32) -> (Vec<u8>, u8) {
    let _busy = BUSY.read().unwrap();
    let mut data = Vec::new();
    let depth = encoder.encode(&scene.texture, &mut data, id);
    let depth = depth.unwrap().unwrap();
    encoder.release().unwrap();
    (data, depth)
}

#[test]
fn a_still_picture_gets_good() {
    for (mut scene, mut encoder, gpu) in encoders(10_000_000) {
        let mut decoder = Decoder::new(&gpu).unwrap();
        scene.draw(0);
        let mut good = None;
        let mut spent = 0.0;
        for id in 0..90 {
            let (data, _) = encode(&mut encoder, &scene, id);
            let picture = decoder.decode(&data).unwrap();
            let texture = picture.texture.clone();
            spent += data.len() as f64 * 8.0 / f64::from(SIZE.0 * SIZE.1);
            if good.is_none() && encoder.is_good(spent) {
                let luma = testing::luma(&gpu, &texture, SIZE);
                good = Some((id, testing::psnr(&scene.luma(), &luma)));
            }
        }
        let name = &gpu.name;
        let (after, psnr) = good.unwrap_or_else(|| panic!("{name}: {spent}"));
        eprintln!("{name}: {psnr:.1} dB after {after} pictures");
        assert!(psnr > 42.0, "{name}: {psnr} dB");
        // No more than it takes: nothing is filled up.
        let (data, _) = encode(&mut encoder, &scene, 90);
        assert!(data.len() < 10_000_000 / 8 / 60 * 11 / 10, "{}", data.len());
    }
}

#[test]
fn it_keeps_to_the_bitrate() {
    for (mut scene, mut encoder, gpu) in encoders(30_000_000) {
        scene.grain = true;
        let mut id = 0;
        let mut second = |encoder: &mut Encoder| {
            let mut bytes = 0;
            for i in 0..90 {
                scene.draw(id * 5);
                let (data, _) = encode(encoder, &scene, id);
                id += 1;
                bytes += if i < 30 { 0 } else { data.len() };
            }
            bytes as f64 * 8.0 / 1e6
        };
        let fast = second(&mut encoder);
        encoder.set_bitrate(5_000_000, 30_000_000);
        let slow = second(&mut encoder);
        encoder.set_bitrate(20_000_000, 30_000_000);
        let again = second(&mut encoder);
        eprintln!("{}: {fast:.1}, {slow:.1} and {again:.1} Mbps", gpu.name);
        assert!(fast < 33.0 && slow < 6.0 && again < 22.0);
        assert!(fast > 15.0 && again > 13.0);
    }
}

/// Bits that nobody would see are left to whoever else uses the network.
#[test]
fn what_is_easy_takes_little() {
    for (mut scene, mut encoder, gpu) in encoders(30_000_000) {
        if !gpu.is_nvidia {
            continue; // others can't be told
        }
        let mut decoder = Decoder::new(&gpu).unwrap();
        let (mut bytes, mut worst) = (0, f64::MAX);
        for id in 0..60 {
            scene.draw(id);
            let (data, _) = encode(&mut encoder, &scene, id);
            let picture = decoder.decode(&data).unwrap();
            if id >= 30 {
                bytes += data.len();
                let luma = testing::luma(&gpu, &picture.texture.clone(), SIZE);
                worst = testing::psnr(&scene.luma(), &luma).min(worst);
            }
        }
        let mbps = bytes as f64 * 2.0 * 8.0 / 1e6;
        eprintln!("{}: {mbps:.1} Mbps for {worst:.1} dB", gpu.name);
        assert!(mbps < 8.0 && worst > 42.0, "{mbps} Mbps, {worst} dB");
    }
}

/// It changes with viewers' connections, and a keyframe is the last thing a bad one needs.
#[test]
fn another_bitrate_takes_no_keyframe() {
    const MOST: u32 = 20_000_000;
    for (mut scene, mut encoder, gpu) in encoders(MOST) {
        let bitrates = [MOST, 5_000_000, 8_000_000, MOST, 10_000_000];
        for (first, bitrate) in (0..).step_by(10).zip(bitrates) {
            encoder.set_bitrate(bitrate, MOST);
            for id in first..first + 10 {
                scene.draw(id);
                let (_, depth) = encode(&mut encoder, &scene, id);
                assert_eq!(depth == 0, id == 0, "{}: {id}, {bitrate}", gpu.name);
            }
        }
    }
}

/// Even where the bitrate leaves little room for them, the first one and those asked for later.
#[test]
fn keyframes_are_never_left_out() {
    for bitrate in [1_000_000, 5_000_000] {
        for (mut scene, mut encoder, gpu) in encoders(bitrate) {
            for id in 0..60 {
                let asked = id % 25 == 24;
                if asked {
                    encoder.request_keyframe();
                }
                scene.draw(id * 5);
                let depth = {
                    let _busy = BUSY.read().unwrap();
                    let nowhere = &mut Vec::new();
                    encoder.encode(&scene.texture, nowhere, id).unwrap()
                };
                encoder.release().unwrap();
                let depth = depth.unwrap_or_else(|| panic!("{}: {id}, {bitrate}", gpu.name));
                assert_eq!(depth == 0, id == 0 || asked, "{}: {id}", gpu.name);
            }
        }
    }
}

/// What viewers lost, and tell of late: again and again.
#[test]
fn losses_are_repaired() {
    for (mut scene, mut encoder, gpu) in encoders(20_000_000) {
        let mut decoder = Decoder::new(&gpu).unwrap();
        let mut keyframes = 0;
        let mut lost = None;
        for id in 0..300 {
            scene.draw(id);
            // Six pictures later, it's told.
            if let Some(first) = lost.filter(|first| id == first + 6) {
                if !encoder.invalidate(first, id - 1).unwrap() {
                    encoder.request_keyframe();
                }
                lost = None;
            }
            let (data, depth) = encode(&mut encoder, &scene, id);
            keyframes += u32::from(depth == 0);
            if id % 25 == 20 {
                lost = Some(id);
            }
            if lost.is_some() {
                continue;
            }
            let picture = decoder.decode(&data);
            let picture = picture.unwrap_or_else(|e| panic!("{id}, depth {depth}: {e:#}"));
            if id % 25 == 1 && id > 50 {
                let texture = picture.texture.clone();
                let luma = testing::luma(&gpu, &texture, SIZE);
                let psnr = testing::psnr(&scene.luma(), &luma);
                assert!(psnr > 30.0, "{}: {id}: {psnr}", gpu.name);
            }
        }
        eprintln!("{}: {keyframes} keyframes", gpu.name);
        assert_eq!(keyframes, 1, "{}", gpu.name);
    }
}

#[test]
fn another_picture_can_be_encoded_after_it() {
    for (_, mut encoder, gpu) in encoders(20_000_000) {
        let mut decoder = Decoder::new(&gpu).unwrap();
        // NVENC takes smaller ones too.
        let sizes: &[_] = match gpu.is_nvidia {
            true => &[SIZE, (640, 480), (1280, 720), SIZE],
            false => &[SIZE, SIZE],
        };
        for (id, &size) in (0..).step_by(10).zip(sizes) {
            let mut scene = Scene::new(&gpu, size);
            scene.draw(7);
            let source = Source {
                gpu: gpu.clone(),
                texture: scene.texture.clone(),
                size,
            };
            encoder.rest().unwrap();
            assert!(encoder.fits(&source));
            let cfg = EncoderConfig {
                bitrate: 10_000_000,
                fps: 30,
            };
            let alone = BUSY.write().unwrap();
            let began = Instant::now();
            encoder.reuse(&source, &cfg).unwrap();
            let took = began.elapsed();
            drop(alone);
            for i in 0..10 {
                let (data, depth) = encode(&mut encoder, &scene, id + i);
                assert_eq!(depth == 0, i == 0);
                assert_eq!(decoder.decode(&data).unwrap().size, size);
            }
            // Intel's takes 30 ms the first time, and twice that beside other tests. Starting over
            // would take it 500.
            let most = if gpu.is_nvidia { 50 } else { 100 };
            assert!(took < Duration::from_millis(most), "{}: {took:?}", gpu.name);
        }
    }
}

/// Captured ones come in a few textures by turns, which may be larger than what's encoded.
#[test]
fn pictures_may_come_from_any_texture() {
    let size = (SIZE.0 - 2, SIZE.1 - 6);
    for gpu in testing::gpus() {
        let mut scenes: Vec<_> = (0..MOST_INPUTS + 2)
            .map(|_| Scene::new(&gpu, SIZE))
            .collect();
        let source = Source {
            gpu: gpu.clone(),
            texture: scenes[0].texture.clone(),
            size,
        };
        let cfg = EncoderConfig {
            bitrate: 30_000_000,
            fps: 60,
        };
        let busy = BUSY.read().unwrap();
        let encoder = Encoder::new(&source, &cfg);
        drop(busy);
        let Ok(mut encoder) = encoder else {
            continue; // as others say
        };
        let mut decoder = Decoder::new(&gpu).unwrap();
        // By turns among a few, then all.
        for id in 0..60 {
            let turns = if id < 40 { 3 } else { scenes.len() };
            let scene = &mut scenes[id as usize % turns];
            scene.draw(id);
            let (data, _) = encode(&mut encoder, scene, id);
            let picture = decoder.decode(&data).unwrap();
            assert_eq!(picture.size, size);
            if id % 10 < 2 && id > 10 {
                let texture = picture.texture.clone();
                let luma = testing::luma(&gpu, &texture, size);
                let whole = scene.luma();
                let rows = whole.chunks(SIZE.0 as usize).take(size.1 as usize);
                let seen: Vec<_> = rows
                    .flat_map(|row| &row[..size.0 as usize])
                    .copied()
                    .collect();
                let psnr = testing::psnr(&seen, &luma);
                assert!(psnr > 32.0, "{}: {id}: {psnr}", gpu.name);
            }
        }
        encoder.rest().unwrap();
    }
}
