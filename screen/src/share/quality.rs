//! What a viewer can get of what's shared: as much as they want, as their connection takes, and as
//! there is.

use crate::kinds::encoder::{EncoderConfig, picture_size};
use koeyo_common::{
    proto::Quality,
    rate::MIN_BITRATE,
    time::{Duration, Instant},
};

/// With this share of the pixels per second, a rendition gets this power of it of the
/// bitrate: there's more to each pixel when there are fewer.
const DETAIL: f64 = 0.75;

// Limits are rounded down to these, so that viewers who want much the same get the same.
pub const LINES: &[u16] = &[2160, 1440, 1080, 900, 720, 540, 480, 360];
const RATES: &[u16] = &[240, 165, 144, 120, 90, 60, 45, 30, 20, 15, 10];
const KBPS: &[u32] = &[
    400_000, 200_000, 100_000, 50_000, 30_000, 20_000, 15_000, 10_000, 7_000, 5_000, 3_000, 2_000,
    1_000,
];

/// The original: no limits.
pub const ORIGINAL: Quality = Quality {
    lines: 0,
    fps: 0,
    kbps: 0,
};

/// A viewer who takes less than this share of the bitrate that the others with the same
/// rendition take...
const SLOW: f64 = 0.6;

/// ...for so long gets a lower one, for the others not to suffer from that.
const SLOW_FOR: Duration = Duration::from_secs(2);

/// Once it takes all that the lower one has for so long, it may have more again. If that's too
/// much, it's twice as long the next time.
const FINE_FOR: Duration = Duration::from_secs(15);

/// The longest of that.
const MOST_PATIENCE: Duration = Duration::from_secs(5 * 60);

/// `wish`, as one of `steps` (the highest comes first). 0, for no limit, if it's none, or no
/// less than what there is.
fn limit<T: Copy + Ord + Default>(wish: T, steps: &[T], original: T) -> T {
    let none = T::default();
    if wish == none {
        return none;
    }
    let least = steps.last().copied().unwrap_or_default();
    let step = (steps.iter().copied()).find(|step| *step <= wish);
    match step.unwrap_or(least) {
        step if step < original => step,
        _ => none,
    }
}

/// `size`, with as many lines as this at most.
pub fn scaled(size: (u32, u32), lines: u16) -> (u32, u32) {
    let (shorter, lines) = (size.0.min(size.1), u32::from(lines));
    if lines == 0 || shorter <= lines {
        return size;
    }
    let scale = |side: u32| (side * lines + shorter / 2) / shorter;
    picture_size(scale(size.0), scale(size.1))
}

/// Whether `a` takes more than `b` of anything.
fn exceeds(a: Quality, b: Quality) -> bool {
    let more = |a: u32, b: u32| b > 0 && (a == 0 || a > b);
    more(a.lines.into(), b.lines.into()) || more(a.fps.into(), b.fps.into()) || more(a.kbps, b.kbps)
}

/// What a quality takes, to compare: the bitrate says most.
pub fn cost(quality: Quality) -> (u32, u32, u32) {
    // (No limit is the most.)
    let least = |limit: u32| limit.wrapping_sub(1);
    (
        least(quality.kbps),
        least(quality.lines.into()),
        least(quality.fps.into()),
    )
}

/// What comes closest to `wish`, of these: the best that doesn't exceed it, or else the least.
pub fn closest(wish: Quality, all: impl Iterator<Item = Quality> + Clone) -> Option<Quality> {
    let within = all.clone().filter(|quality| !exceeds(*quality, wish));
    let best = within.max_by_key(|quality| cost(*quality));
    best.or_else(|| all.min_by_key(|quality| cost(*quality)))
}

/// `wish`, but no more than `most` of anything.
pub fn within(wish: Quality, most: Quality) -> Quality {
    fn lower<T: Copy + Ord + Default>(a: T, b: T) -> T {
        let limits = [a, b].into_iter().filter(|limit| *limit != T::default());
        limits.min().unwrap_or_default()
    }
    Quality {
        lines: lower(wish.lines, most.lines),
        fps: lower(wish.fps, most.fps),
        kbps: lower(wish.kbps, most.kbps),
    }
}

/// How a viewer's connection does.
pub struct Link {
    /// The most that it's given, since it took no more.
    pub most: Quality,
    /// Since when it's been too slow for what it gets, or fine with it.
    slow: Option<Instant>,
    fine: Option<Instant>,
    patience: Duration,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            most: ORIGINAL,
            slow: None,
            fine: None,
            patience: FINE_FOR,
        }
    }
}

impl Link {
    /// Takes the bitrate that it gets on with, the most that its rendition has, and what the
    /// others who get that take.
    pub fn follow(&mut self, now: Instant, takes: u32, all: u32, others: Option<u32>) {
        let takes_of = |share: f64, of: u32| f64::from(takes) < share * f64::from(of);
        if !others.is_some_and(|others| takes_of(SLOW, others)) {
            self.slow = None;
        } else if now - *self.slow.get_or_insert(now) >= SLOW_FOR {
            let kbps = limit((takes / 1000).max(1), KBPS, u32::MAX);
            // With so little, a smaller picture looks better.
            let lines = match kbps {
                0..=2_000 => 540,
                2_001..=5_000 => 720,
                5_001..=10_000 => 1080,
                _ => 0,
            };
            if self.most != ORIGINAL {
                self.patience = (self.patience * 2).min(MOST_PATIENCE);
            }
            self.most = Quality {
                kbps,
                lines,
                fps: 0,
            };
            (self.slow, self.fine) = (None, None);
        }
        if self.most == ORIGINAL || takes < all {
            self.fine = None;
        } else if now - *self.fine.get_or_insert(now) >= self.patience {
            // Back to what it wants. If that's too much still, it'll be longer.
            self.patience = (self.patience * 2).min(MOST_PATIENCE);
            self.most = ORIGINAL;
            self.fine = None;
        }
    }
}

/// The highest bitrate for this quality, in bits per second.
pub fn bitrate(quality: Quality, cfg: &EncoderConfig, size: Option<(u32, u32)>) -> u32 {
    let all = f64::from(cfg.bitrate);
    let pixels = size.map_or(1.0, |size| {
        let area = |(width, height): (u32, u32)| f64::from(width) * f64::from(height);
        area(scaled(size, quality.lines)) / area(size)
    });
    let frames = match quality.fps {
        0 => 1.0,
        fps => (f64::from(fps) / f64::from(cfg.fps)).min(1.0),
    };
    let least = f64::from(MIN_BITRATE).min(all);
    let bitrate = (all * (pixels * frames).powf(DETAIL)).max(least) as u32;
    match quality.kbps {
        0 => bitrate,
        kbps => bitrate.min(kbps * 1000),
    }
}

/// Whoever wants about so many pictures per second, `of` those there are, gets one in so many of
/// them, for all to be shown equally long. (That's how screens are shared, too: 72 of 144 for 60.
/// So those who want 60 of these 72 get all of them.)
pub fn every(fps: u16, of: u32) -> u32 {
    match fps {
        0 => 1,
        fps => (f64::from(of) / f64::from(fps)).round().max(1.0) as u32,
    }
}

/// What a viewer gets that wants this, if it can be had.
pub fn settle(wish: Quality, cfg: &EncoderConfig, size: Option<(u32, u32)>) -> Quality {
    let small = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
    let lines = size.map_or(u16::MAX, |(width, height)| small(width.min(height)));
    let mut settled = Quality {
        lines: limit(wish.lines, LINES, lines),
        fps: match every(limit(wish.fps, RATES, small(cfg.fps)), cfg.fps) {
            1 => 0,
            n => small((cfg.fps + n / 2) / n),
        },
        kbps: 0,
    };
    settled.kbps = limit(wish.kbps, KBPS, bitrate(settled, cfg, size) / 1000);
    settled
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (2560, 1440);

    const CFG: EncoderConfig = EncoderConfig {
        bitrate: 20_000_000,
        fps: 100,
    };

    const fn lines(lines: u16) -> Quality {
        Quality { lines, ..ORIGINAL }
    }

    #[test]
    fn limits_are_steps_below_the_original() {
        assert_eq!(limit(0, LINES, 1440), 0);
        assert_eq!(limit(1080, LINES, 1440), 1080);
        assert_eq!(limit(1100, LINES, 1440), 1080);
        assert_eq!(limit(1440, LINES, 1440), 0);
        assert_eq!(limit(2160, LINES, 1440), 0);
        assert_eq!(limit(u16::MAX, LINES, 1440), 0);
        assert_eq!(limit(1, LINES, 1440), 360);
        assert_eq!(limit(1, LINES, 200), 0);
    }

    #[test]
    fn scaled_pictures_keep_their_shape() {
        assert_eq!(scaled(SIZE, 0), SIZE);
        assert_eq!(scaled(SIZE, 1080), (1920, 1080));
        assert_eq!(scaled(SIZE, 1440), SIZE);
        assert_eq!(scaled((1440, 2560), 1080), (1080, 1920));
        assert_eq!(scaled((3440, 1440), 1080), (2580, 1080));
        assert_eq!(scaled((1366, 768), 720), (1280, 720));
        assert_eq!(scaled((640, 480), 720), (640, 480));
    }

    #[test]
    fn pictures_are_left_out_evenly() {
        // What's shared, what a viewer wants of it, and what they get: 0 is all of it.
        for (shared, wanted, given) in [
            (60, 60, 0),
            (60, 144, 0),
            (72, 60, 0),
            (75, 60, 0),
            (120, 60, 60),
            (144, 60, 72),
            (144, 30, 29),
            (165, 60, 55),
            (240, 60, 60),
            (240, 144, 120),
            (240, 120, 120),
            (30, 15, 15),
        ] {
            let cfg = EncoderConfig { fps: shared, ..CFG };
            let wish = Quality {
                fps: wanted,
                ..ORIGINAL
            };
            let settled = settle(wish, &cfg, Some(SIZE)).fps;
            assert_eq!(settled, given, "{wanted} of {shared}");
        }
        assert_eq!([0, 72, 48].map(|fps| every(fps, 144)), [1, 2, 3]);
    }

    #[test]
    fn less_takes_less() {
        let most = Some((7680, 4320));
        let least_of = |quality| bitrate(quality, &CFG, most);
        let bitrate = |quality| bitrate(quality, &CFG, Some(SIZE));
        assert_eq!(bitrate(ORIGINAL), 20_000_000);
        // A quarter of the pixels gets more than a quarter of the bitrate.
        assert!((5_500_000..8_500_000).contains(&bitrate(lines(720))));
        assert!(bitrate(lines(360)) < bitrate(lines(720)));
        let slow = Quality {
            fps: 30,
            ..ORIGINAL
        };
        assert!((6_500_000..9_500_000).contains(&bitrate(slow)));
        let cheap = Quality {
            kbps: 1000,
            ..lines(1080)
        };
        assert_eq!(bitrate(cheap), 1_000_000);
        let least = Quality {
            lines: 360,
            fps: 10,
            ..ORIGINAL
        };
        assert_eq!(least_of(least), MIN_BITRATE);
    }

    #[test]
    fn the_closest_exceeds_nothing_if_possible() {
        let all = [ORIGINAL, lines(1080), lines(720)];
        let closest = |wish| closest(wish, all.into_iter()).unwrap();
        assert_eq!(closest(lines(1440)), lines(1080));
        assert_eq!(closest(lines(900)), lines(720));
        assert_eq!(closest(lines(360)), lines(720));
        let slow = Quality {
            fps: 30,
            ..ORIGINAL
        };
        assert_eq!(closest(slow), lines(720));
    }

    #[test]
    fn slow_connections_hold_nobody_up() {
        let start = Instant::now();
        let secs = Duration::from_secs_f64;
        let mut link = Link::default();
        // Alone, it's the rendition that gets a lower bitrate.
        link.follow(start, 3_000_000, 20_000_000, None);
        link.follow(start + secs(9.0), 3_000_000, 20_000_000, None);
        assert_eq!(link.most, ORIGINAL);
        // It has to last.
        link.follow(start + secs(10.0), 3_000_000, 20_000_000, Some(20_000_000));
        link.follow(start + secs(11.0), 3_000_000, 20_000_000, Some(20_000_000));
        assert_eq!(link.most, ORIGINAL);
        link.follow(start + secs(12.0), 3_200_000, 20_000_000, Some(20_000_000));
        let lower = Quality {
            kbps: 3_000,
            lines: 720,
            fps: 0,
        };
        assert_eq!(link.most, lower);
        // Once that's fine for long enough, it tries again, and takes longer the next time.
        link.follow(start + secs(13.0), 3_000_000, 3_000_000, None);
        link.follow(start + secs(27.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, lower);
        link.follow(start + secs(28.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, ORIGINAL);
        link.follow(start + secs(30.0), 3_000_000, 20_000_000, Some(20_000_000));
        link.follow(start + secs(32.0), 3_000_000, 20_000_000, Some(20_000_000));
        link.follow(start + secs(33.0), 3_000_000, 3_000_000, None);
        link.follow(start + secs(60.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, lower);
        link.follow(start + secs(63.0), 3_000_000, 3_000_000, None);
        assert_eq!(link.most, ORIGINAL);
        let wish = Quality {
            kbps: 1_000,
            ..lines(1080)
        };
        assert_eq!(within(wish, lower), Quality { lines: 720, ..wish });
    }
}
